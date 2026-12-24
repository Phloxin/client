// Where a chat's list stands, and keeping it there.
//
// GPUI's list keeps its own top row in place. That is not enough for a chat: its top row may be one
// that goes or moves when a page arrives above (a loader, a day line, a name over a group), and a
// list a little above its foot is to follow new messages all the same. So [`Place`] says what is to
// stay where: the foot, or one message at one height. [`FeedList`] lays the list out, and where that
// put something else there, moves the list and lays it out again before anything is painted.

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, Entity, FocusHandle,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, LayoutId, ListAlignment,
    ListOffset, ListState, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Size, Style, Window, list, point, prelude::*, px, relative,
};
use pylon_client_state::chat::rows::{Edit, RowId};

use super::ChatFeedView;
use crate::views::parts::BoundsSlot;

/// A list this close to its foot follows new messages.
pub(super) const FOLLOWS_WITHIN: Pixels = px(80.0);
/// How much is laid out beyond the visible part, on either side. More than the distance at which a
/// page is asked for, so that a distance below that is a measured one.
const BEYOND: Pixels = px(600.0);
/// Less than this off its place is left alone: at a fractional scale nothing ever matches.
const SLACK: Pixels = px(1.0);
/// How high a row is taken to be until it is laid out, which decides where the scrollbar stands and
/// nothing else.
const ROW_GUESS: Pixels = px(56.0);
/// How often one frame may lay the list out. Two are enough unless what is held is far off.
const PASSES: usize = 6;

/// What stays where it is while rows come, go and change their height.
#[derive(Clone, Debug, PartialEq)]
enum Hold {
    /// The foot of the list.
    Foot,
    /// The top of this row, so far under the top of the list.
    Row { id: RowId, y: Pixels },
    /// This row goes to a place of its own, which depends on heights not known yet.
    Landing(Target),
    /// Nothing yet: the next layout says what there is.
    Nothing,
}

/// A row and where it is to be brought.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Target {
    pub row: RowId,
    /// A share of the list's height, from its top.
    pub at: f32,
    /// Its middle goes there, not its top.
    pub middle: bool,
}

/// A row as it was laid out, from the top of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Drawn {
    pub index: usize,
    pub top: Pixels,
    pub bottom: Pixels,
}

/// What the last layout came to.
#[derive(Clone, Debug, Default)]
struct Laid {
    size: Size<Pixels>,
    above: Pixels,
    below: Pixels,
    drawn: Vec<Drawn>,
}

/// What the window of messages is, as far as the place depends on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reach {
    pub at_start: bool,
    pub at_latest: bool,
}

/// Where the "New" line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinePlace {
    Above,
    InView,
    Below,
}

/// What in a row may have the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Keeper {
    Editor,
    Selection,
    /// The field that adds an option to a poll.
    Field,
}

type Seen = Rc<RefCell<Vec<(usize, Bounds<Pixels>)>>>;

pub(super) struct Place {
    list: ListState,
    ids: Vec<RowId>,
    reach: Reach,
    hold: Hold,
    /// The user has scrolled since the last layout.
    scrolled: Rc<Cell<bool>>,
    /// Rows came, went or changed since the last layout.
    changed: bool,
    laid: Laid,
    seen: Seen,
    /// How far off the held row was when the list was last moved for it.
    missed_by: Option<Pixels>,
    /// The rows that are laid out even out of sight while the keyboard is in them, by [`Keeper`].
    kept: [Option<(RowId, FocusHandle)>; 3],
    /// A part of a row that is to be in sight after the next layout, and where it was laid out.
    reveal: Option<(RowId, BoundsSlot)>,
}

impl Place {
    pub fn new() -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, BEYOND);
        let scrolled = Rc::new(Cell::new(false));
        let noted = Rc::clone(&scrolled);
        list.set_scroll_handler(move |_, _, _| noted.set(true));
        Self {
            list,
            ids: Vec::new(),
            reach: Reach::default(),
            hold: Hold::Foot,
            scrolled,
            changed: false,
            laid: Laid::default(),
            seen: Seen::default(),
            missed_by: None,
            kept: [None, None, None],
            reveal: None,
        }
    }

    pub fn ids(&self) -> &[RowId] {
        &self.ids
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.list.item_count()
    }

    /// The message held and its place, unless the list follows or holds nothing.
    #[cfg(test)]
    pub fn held(&self) -> Option<(u64, f32)> {
        match &self.hold {
            Hold::Row {
                id: RowId::Message(id),
                y,
            } => Some((id.as_u64()?, f32::from(*y))),
            _ => None,
        }
    }

    pub fn index_of(&self, id: &RowId) -> Option<usize> {
        self.ids.iter().position(|row| row == id)
    }

    /// The list has room to show something.
    pub fn in_sight(&self) -> bool {
        self.laid.size.height > px(0.0)
    }

    /// How much there is above the visible part. Exact up to a page's distance and beyond, a guess
    /// further off, where rows are not measured.
    pub fn above(&self) -> Pixels {
        self.laid.above
    }

    /// The same below it.
    pub fn below(&self) -> Pixels {
        self.laid.below
    }

    pub fn height(&self) -> Pixels {
        self.laid.size.height
    }

    /// The indices of the rows on screen.
    #[cfg(test)]
    pub fn visible(&self) -> Range<usize> {
        match (self.laid.drawn.first(), self.laid.drawn.last()) {
            (Some(first), Some(last)) => first.index..last.index + 1,
            _ => 0..0,
        }
    }

    pub fn is_on_screen(&self, id: &RowId) -> bool {
        self.drawn(id).is_some()
    }

    /// The rows on screen, by their places under the top of the list.
    pub fn on_screen(&self) -> &[Drawn] {
        &self.laid.drawn
    }

    // ── Between two layouts ────────────────────────────────────────────────

    /// The rows are others altogether: the list starts at its foot.
    pub fn reset(&mut self, ids: Vec<RowId>) {
        self.list.reset_with_uniform_height(ids.len(), ROW_GUESS);
        self.ids = ids;
        self.keep(|_| true);
        self.hold = Hold::Foot;
        self.scrolled.set(false);
        self.changed = true;
        self.laid.drawn.clear();
    }

    /// The rows changed as `edit` says and are `ids` now.
    pub fn edit(&mut self, edit: &Edit, ids: Vec<RowId>) {
        let top = self.ids.get(self.list.logical_scroll_top().item_ix);
        let top_may_move = !matches!(top, Some(RowId::Message(_)));
        let held = |place: &Self| match &place.hold {
            Hold::Row { id, .. } => place.index_of(id),
            _ => None,
        };
        let held_before = held(self);
        for splice in &edit.splices {
            let replaced = splice.start..splice.start + splice.removed;
            self.list.splice(replaced, splice.inserted);
        }
        for changed in &edit.changed {
            self.list.remeasure_items(only(changed.index));
        }
        let before = std::mem::replace(&mut self.ids, ids);
        self.changed = true;
        self.keep(|row| !before.contains(row));
        if let Hold::Row { id, .. } = &self.hold
            && self.index_of(id).is_none()
        {
            self.hold = self.another(id, &before);
        }
        // Rows came between a loader or day line at the top and the message held. Where that row
        // is now says nothing about the message: this saves laying out what is there.
        if top_may_move
            && let Some(index) = held(self)
            && Some(index) != held_before
        {
            self.bring_to_top(index);
        }
    }

    /// The row held is gone: another that was on screen with it, first of those under it.
    fn another(&self, gone: &RowId, before: &[RowId]) -> Hold {
        let was = before.iter().position(|id| id == gone);
        let stays = |drawn: &&Drawn| {
            before
                .get(drawn.index)
                .is_some_and(|id| matches!(id, RowId::Message(_)) && self.index_of(id).is_some())
        };
        let drawn = &self.laid.drawn;
        let under = drawn
            .iter()
            .filter(|drawn| Some(drawn.index) > was)
            .find(stays);
        let over = || {
            let mut over = drawn.iter().rev();
            over.find(|drawn| Some(drawn.index) < was && stays(drawn))
        };
        match under.or_else(over) {
            Some(drawn) => Hold::Row {
                id: before[drawn.index].clone(),
                y: drawn.top,
            },
            None => Hold::Nothing,
        }
    }

    /// A row's height may be another than was measured.
    pub fn remeasure(&mut self, index: usize) {
        self.list.remeasure_items(only(index));
        self.changed = true;
    }

    /// Any row's height may be: the letters are other ones.
    pub fn remeasure_all(&mut self) {
        self.list.remeasure_items(0..self.ids.len());
        self.changed = true;
    }

    /// Has the row whose `keeper` holds the keyboard laid out wherever the list is, or no row any
    /// more.
    pub fn keep_laid_out(&mut self, keeper: Keeper, row: Option<(RowId, FocusHandle)>) {
        let before = std::mem::replace(&mut self.kept[keeper as usize], row.clone());
        for (row, _) in before.into_iter().chain(row) {
            self.give_focus(&row);
        }
        // An editor makes its row higher or lower. A selection moves nothing, and a list a little
        // above its foot is not to go there because of one.
        self.changed |= keeper != Keeper::Selection;
    }

    /// The row that is laid out for this keeper.
    pub fn kept(&self, keeper: Keeper) -> Option<&RowId> {
        self.kept[keeper as usize].as_ref().map(|(row, _)| row)
    }

    fn keep(&self, which: impl Fn(&RowId) -> bool) {
        for (row, _) in self.kept.iter().flatten().filter(|(row, _)| which(row)) {
            self.give_focus(row);
        }
    }

    /// Tells the list what in this row may have the keyboard. It knows of one thing in each row.
    fn give_focus(&self, row: &RowId) {
        let Some(index) = self.index_of(row) else {
            return;
        };
        let mut kept = self.kept.iter().flatten();
        let focus = kept.find(|(kept, _)| kept == row);
        let top = self.list.logical_scroll_top();
        self.list
            .splice_focusable(only(index), [focus.map(|(_, focus)| focus.clone())]);
        if top.item_ix == index {
            // The list takes the row for another one and would begin at its top.
            self.list.scroll_to(top);
        }
    }

    /// Brings this part of a row into view if it is not, by the shortest way.
    pub fn reveal(&mut self, row: RowId, part: BoundsSlot) {
        self.reveal = Some((row, part));
    }

    /// Goes to a share of the whole way from the first loaded row to the last.
    pub fn go_to_share(&mut self, share: f32) {
        let all = self.list.max_offset_for_scrollbar().y;
        self.list
            .set_offset_from_scrollbar(point(px(0.0), -(all * share.clamp(0.0, 1.0))));
        self.scrolled.set(true);
    }

    /// Scrolls down by so much, or up when it is negative.
    pub fn scroll_by(&mut self, by: Pixels) {
        self.list.scroll_by(by);
        self.scrolled.set(true);
    }

    /// How far the loaded rows reach, from the next layout on.
    pub fn set_reach(&mut self, reach: Reach) {
        self.reach = reach;
    }

    /// Goes to the newest message and stays there.
    pub fn go_to_foot(&mut self) {
        self.scrolled.set(false);
        self.hold = Hold::Foot;
        self.changed = true;
    }

    pub fn land(&mut self, target: Target) {
        self.scrolled.set(false);
        self.hold = Hold::Landing(target);
        self.changed = true;
    }

    /// Whether the list stays at the newest message.
    pub fn follows(&self) -> bool {
        self.hold == Hold::Foot && self.reach.at_latest
    }

    /// Holds what the user scrolled to. To be called first of all in a frame: its place comes from the
    /// rows and heights as they were when they scrolled.
    pub fn follow_scroll(&mut self) {
        if !self.scrolled.take() {
            return;
        }
        let (above, below) = self.distances();
        (self.laid.above, self.laid.below) = (above, below);
        if self.reach.at_latest && below < FOLLOWS_WITHIN {
            self.hold = Hold::Foot;
            return;
        }
        if self.list.logical_scroll_top().item_ix >= self.ids.len() && above > px(0.0) {
            // At the very end the list names no row that it could be asked about.
            self.list
                .set_offset_from_scrollbar(point(px(0.0), px(0.01) - above));
        }
        let view = self.list.viewport_bounds();
        let mut drawn = Vec::new();
        for index in self.list.logical_scroll_top().item_ix..self.ids.len() {
            let Some(bounds) = self.list.bounds_for_item(index) else {
                break;
            };
            if bounds.top() >= view.bottom() {
                break;
            }
            drawn.push(Drawn {
                index,
                top: bounds.top() - view.top(),
                bottom: bounds.bottom() - view.top(),
            });
        }
        self.laid.drawn = drawn;
        self.hold = self.row_to_hold();
    }

    /// The first message on screen. Not the first of all while older ones can still come: its day
    /// line and its name go when others arrive above it, and its text would move by their height.
    fn row_to_hold(&self) -> Hold {
        let is_message = |id: &RowId| matches!(id, RowId::Message(_));
        let first = self.ids.iter().position(is_message);
        let mut messages = self
            .laid
            .drawn
            .iter()
            .filter(|drawn| drawn.bottom > px(0.0) && is_message(&self.ids[drawn.index]));
        let Some(mut held) = messages.next() else {
            return Hold::Nothing;
        };
        if Some(held.index) == first && !self.reach.at_start {
            held = messages.next().unwrap_or(held);
        }
        Hold::Row {
            id: self.ids[held.index].clone(),
            y: held.top,
        }
    }

    // ── In a layout ────────────────────────────────────────────────────────

    /// What the list says is above and below its visible part.
    fn distances(&self) -> (Pixels, Pixels) {
        let above = (-self.list.scroll_px_offset_for_scrollbar().y).max(px(0.0));
        let all = self.list.max_offset_for_scrollbar().y;
        (above, (all - above).max(px(0.0)))
    }

    /// Before the first pass of a layout.
    fn begin(&mut self) {
        self.missed_by = None;
        if let Hold::Landing(target) = &self.hold {
            match self.index_of(&target.row) {
                Some(index) => self.bring_to_top(index),
                None => self.hold = Hold::Nothing,
            }
        }
    }

    fn bring_to_top(&self, index: usize) {
        self.list.scroll_to(ListOffset {
            item_ix: index,
            offset_in_item: px(0.0),
        });
    }

    /// After a pass. `false`: the list was moved and has to be laid out again.
    fn settle(&mut self, bounds: Bounds<Pixels>, last: bool) -> bool {
        let mut drawn: Vec<Drawn> = Vec::with_capacity(self.laid.drawn.len());
        for (index, row) in self.seen.borrow().iter() {
            // A row far off that is drawn for the keyboard's sake comes after the visible ones.
            if drawn.last().is_none_or(|above| above.index + 1 == *index) {
                drawn.push(Drawn {
                    index: *index,
                    top: row.top() - bounds.top(),
                    bottom: row.bottom() - bounds.top(),
                });
            }
        }
        let (above, below) = self.distances();
        let was = std::mem::replace(
            &mut self.laid,
            Laid {
                size: bounds.size,
                above,
                below,
                drawn,
            },
        );
        if let Hold::Landing(target) = &self.hold {
            let row = self.drawn(&target.row);
            if let Some(row) = row {
                let part = if target.middle {
                    (row.bottom - row.top) / 2.0
                } else {
                    px(0.0)
                };
                self.hold = Hold::Row {
                    id: target.row.clone(),
                    y: bounds.size.height * target.at - part,
                };
            }
        }
        let settled = match &self.hold {
            Hold::Foot => {
                let moved = self.changed || was.size != bounds.size;
                let off = below > px(0.5) && (moved || (below - was.below).abs() >= SLACK);
                if off && !last {
                    self.list.scroll_to_end();
                    self.changed = false;
                }
                !off
            }
            Hold::Row { id, y } => match self.drawn(id) {
                Some(row) => {
                    // Of a message that is no longer as high as what was scrolled past, the end stays.
                    let y = (*y).max(SLACK - (row.bottom - row.top));
                    let off = row.top - y;
                    let stuck = self
                        .missed_by
                        .is_some_and(|before| (before - off).abs() < px(0.5));
                    if off.abs() < SLACK {
                        true
                    } else if stuck {
                        // The list ends before it could get there.
                        self.hold = Hold::Row {
                            id: id.clone(),
                            y: row.top,
                        };
                        true
                    } else {
                        self.missed_by = Some(off);
                        self.list
                            .set_offset_from_scrollbar(point(px(0.0), -(above + off)));
                        false
                    }
                }
                // Its place is under the visible part, which has become lower. The list keeps what
                // is at its top by itself.
                None if *y >= bounds.size.height => true,
                None => match self.index_of(id) {
                    Some(index) => {
                        self.bring_to_top(index);
                        false
                    }
                    None => true,
                },
            },
            Hold::Landing(target) => {
                if let Some(index) = self.index_of(&target.row) {
                    self.bring_to_top(index);
                }
                false
            }
            Hold::Nothing => true,
        };
        let settled = settled && (last || self.reveal_settled(bounds));
        if !settled && !last {
            // The next pass is compared with the frame before, not with this one.
            self.laid.size = was.size;
            return false;
        }
        self.changed = false;
        if self.reach.at_latest && self.laid.below < FOLLOWS_WITHIN {
            self.hold = Hold::Foot;
        } else {
            // The same row keeps the place it was meant to have, not the one it got within the slack.
            let next = self.row_to_hold();
            let same = matches!((&self.hold, &next), (Hold::Row { id: held, .. }, Hold::Row { id, .. }) if held == id);
            if !same || !settled {
                self.hold = next;
            }
        }
        true
    }

    /// Whether what is to be in sight is. If not, the list was moved.
    fn reveal_settled(&mut self, bounds: Bounds<Pixels>) -> bool {
        let Some((id, part)) = self.reveal.clone() else {
            return true;
        };
        let Some(row) = self.drawn(&id) else {
            let Some(index) = self.index_of(&id) else {
                self.reveal = None;
                return true;
            };
            self.hold = Hold::Row { id, y: px(0.0) };
            self.bring_to_top(index);
            return false;
        };
        self.reveal = None;
        let part = part.get();
        let (over, under) = (part.top() - bounds.top(), part.bottom() - bounds.bottom());
        let off = if over < px(0.0) {
            over
        } else {
            under.min(over).max(px(0.0))
        };
        if off.abs() < SLACK {
            return true;
        }
        self.missed_by = None;
        self.hold = Hold::Row {
            id,
            y: row.top - off,
        };
        self.list
            .set_offset_from_scrollbar(point(px(0.0), -(self.laid.above + off)));
        false
    }

    fn drawn(&self, id: &RowId) -> Option<Drawn> {
        let mut drawn = self.laid.drawn.iter();
        // Between a change of the rows and the next layout the rows drawn are still the old ones,
        // which the list may have become too short for.
        drawn
            .find(|row| self.ids.get(row.index) == Some(id))
            .copied()
    }

    /// Where a row is against the visible part, by its top.
    pub fn line_place(&self, id: &RowId) -> Option<LinePlace> {
        let index = self.index_of(id)?;
        if let Some(row) = self.drawn(id) {
            return Some(if row.top < px(0.0) {
                LinePlace::Above
            } else if row.top < self.laid.size.height {
                LinePlace::InView
            } else {
                LinePlace::Below
            });
        }
        let first = self.laid.drawn.first()?.index;
        Some(if index < first {
            LinePlace::Above
        } else {
            LinePlace::Below
        })
    }

    /// A row's top under the top of the list, while it is on screen.
    #[cfg(test)]
    pub fn top_of(&self, id: &RowId) -> Option<Pixels> {
        self.drawn(id).map(|row| row.top)
    }

    #[cfg(test)]
    pub fn height_of(&self, id: &RowId) -> Option<Pixels> {
        self.drawn(id).map(|row| row.bottom - row.top)
    }
}

fn only(index: usize) -> Range<usize> {
    index..index + 1
}

/// The list of a feed, filling its room, with what lies over it.
pub(super) struct FeedList {
    feed: Entity<ChatFeedView>,
}

impl FeedList {
    pub fn new(feed: Entity<ChatFeedView>) -> Self {
        Self { feed }
    }
}

pub(super) struct Prepared {
    list: AnyElement,
    over: AnyElement,
    /// The whole list, for the pointer.
    hitbox: Hitbox,
    /// The bar over a message, which hides from the pointer what is behind it.
    bar: Option<Hitbox>,
}

impl Element for FeedList {
    type RequestLayoutState = ();
    type PrepaintState = Option<Prepared>;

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
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Prepared> {
        let (state, seen) = self.feed.update(cx, |feed, _| {
            feed.place.begin();
            feed.cards.width = bounds.size.width;
            (feed.place.list.clone(), Rc::clone(&feed.place.seen))
        });
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let mut pass = 0;
        let list = loop {
            pass += 1;
            let laid = window.transact(|window| {
                seen.borrow_mut().clear();
                let (feed, noted) = (self.feed.clone(), Rc::clone(&seen));
                let mut list = list(state.clone(), move |index, window, cx| {
                    let row = feed.update(cx, |feed, cx| feed.render_row(index, window, cx));
                    let seen = Rc::clone(&noted);
                    Noted { index, row, seen }.into_any_element()
                })
                .size_full()
                .into_any_element();
                list.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
                let settled = self
                    .feed
                    .update(cx, |feed, _| feed.place.settle(bounds, pass == PASSES));
                if settled { Ok(list) } else { Err(()) }
            });
            if let Ok(list) = laid {
                break list;
            }
        };
        let (mut over, bar) = self.feed.update(cx, |feed, cx| feed.laid_out(bounds, cx));
        let bar = bar.map(|at| window.insert_hitbox(at, HitboxBehavior::BlockMouseExceptScroll));
        over.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
        Some(Prepared {
            list,
            over,
            hitbox,
            bar,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        prepared: &mut Option<Prepared>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(prepared) = prepared {
            prepared.list.paint(window, cx);
            prepared.over.paint(window, cx);
            self.listen(prepared, window);
        }
    }
}

impl FeedList {
    /// Tells the feed where the pointer is and what it holds. Heard before anything in the list, which
    /// may keep an event for itself.
    fn listen(&self, prepared: &Prepared, window: &mut Window) {
        let (feed, list, bar) = (
            self.feed.clone(),
            prepared.hitbox.clone(),
            prepared.bar.clone(),
        );
        let on_messages = move |window: &Window| {
            list.is_hovered(window) || bar.as_ref().is_some_and(|bar| bar.is_hovered(window))
        };
        let on_press = on_messages.clone();
        let list = prepared.hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                let direct = event.pressed_button.is_none() && on_messages(window);
                let over = list.should_handle_scroll(window);
                let holds = event.pressed_button == Some(MouseButton::Left);
                feed.update(cx, |feed, cx| {
                    feed.pointer_moved(event.position, over, direct, holds, cx);
                    feed.drag_selects(event.position, holds, window, cx);
                });
            }
        });
        let feed = self.feed.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture {
                feed.update(cx, |feed, cx| feed.pointer_left(cx));
            }
        });
        let feed = self.feed.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                let on_messages = on_press(window);
                feed.update(cx, |feed, cx| {
                    feed.pressed(event.position, on_messages, cx);
                    let shift = event.modifiers.shift;
                    feed.press_selects(event.position, on_messages, shift, cx);
                });
            }
        });
        let feed = self.feed.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                feed.update(cx, |feed, cx| {
                    feed.let_go_of_the_bar(cx);
                    feed.release_selects(cx);
                });
            }
        });
    }
}

/// A row of the list that notes where it was put.
struct Noted {
    index: usize,
    row: AnyElement,
    seen: Seen,
}

impl Element for Noted {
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
        (self.row.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.seen.borrow_mut().push((self.index, bounds));
        self.row.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.row.paint(window, cx);
    }
}
