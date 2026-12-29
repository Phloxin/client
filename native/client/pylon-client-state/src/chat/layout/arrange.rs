//! Moving tabs, splitting and closing panes, and the arithmetic of a tab drag and of the divider.

use super::content::{PaneId, TabId};
use super::model::{
    Layout, MAX_SPLIT_RATIO, MIN_PANE_HEIGHT, MIN_PANE_WIDTH, MIN_SPLIT_RATIO, Pane, Side,
    SplitDirection,
};

/// How far a pressed tab moves before it is being dragged.
pub const DRAG_THRESHOLD: f32 = 4.0;
/// The share of the canvas from each edge within which a dragged tab splits toward that edge.
pub const EDGE_ZONE: f32 = 0.25;

/// Whether a canvas of this size has room for a split toward `side`.
pub fn split_fits(side: Side, width: f32, height: f32) -> bool {
    match side.direction() {
        SplitDirection::Row => width >= 2.0 * MIN_PANE_WIDTH,
        SplitDirection::Column => height >= 2.0 * MIN_PANE_HEIGHT,
    }
}

/// The split a tab dropped at (`x`, `y`) on a single pane's canvas makes: toward the nearest edge
/// that has room for one, if the pointer is within its zone.
pub fn edge_drop(x: f32, y: f32, width: f32, height: f32) -> Option<Side> {
    if !(0.0..=width).contains(&x) || !(0.0..=height).contains(&y) {
        return None;
    }
    [
        (Side::Left, x / width),
        (Side::Right, (width - x) / width),
        (Side::Top, y / height),
        (Side::Bottom, (height - y) / height),
    ]
    .into_iter()
    .filter(|&(side, _)| split_fits(side, width, height))
    .min_by(|a, b| a.1.total_cmp(&b.1))
    .filter(|&(_, depth)| depth < EDGE_ZONE)
    .map(|(side, _)| side)
}

/// The ratio a divider dragged to `at`, on a canvas `length` long in the split's direction, gives:
/// within the ratio's bounds and leaving both panes their minimum. `None` where the canvas is too
/// small to leave both that.
pub fn divider_ratio(at: f32, length: f32, direction: SplitDirection) -> Option<f32> {
    let minimum = match direction {
        SplitDirection::Row => MIN_PANE_WIDTH,
        SplitDirection::Column => MIN_PANE_HEIGHT,
    };
    let floor = minimum / length;
    let low = MIN_SPLIT_RATIO.max(floor);
    let high = MAX_SPLIT_RATIO.min(1.0 - floor);
    let ratio = at / length;
    (length > 0.0 && low <= high && ratio.is_finite()).then(|| ratio.clamp(low, high))
}

pub(super) fn clamp_ratio(ratio: f32) -> f32 {
    ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
}

impl Layout {
    /// Group tabs lead whichever pane holds them, Chat before Streams.
    fn group_first(&self, tabs: &mut [TabId]) {
        if let Some(group) = &self.connected {
            tabs.sort_by_key(|&tab| {
                if tab == group.chat {
                    0
                } else if tab == group.streams {
                    1
                } else {
                    2
                }
            });
        }
    }

    /// `pane`'s strip with `tab` put at `index` among its other tabs, clamped so the group stays
    /// the leading segment.
    fn placed(&self, pane: &Pane, tab: TabId, index: usize) -> Vec<TabId> {
        let mut tabs: Vec<TabId> = pane
            .tabs
            .iter()
            .copied()
            .filter(|&other| other != tab)
            .collect();
        let lead = self.group_count(&tabs);
        let at = index.min(tabs.len());
        let at = if self.is_group_tab(tab) {
            at.min(lead)
        } else {
            at.max(lead)
        };
        tabs.insert(at, tab);
        self.group_first(&mut tabs);
        tabs
    }

    /// Puts `tab` into `pane` at `index` and brings it to the front there.
    pub(super) fn place_in(&mut self, pane: PaneId, tab: TabId, index: usize) {
        let Some(tabs) = self.pane(pane).map(|pane| self.placed(pane, tab, index)) else {
            return;
        };
        if let Some(pane) = self.pane_mut(pane) {
            pane.tabs = tabs;
            pane.active = Some(tab);
        }
    }

    /// The strip `to` would have after [`Layout::move_tab`], for showing a drop before it is made.
    /// Unlike the move it keeps a copy of the same content that the pane already holds. Empty for
    /// a pane there is none of.
    pub fn move_order(&self, tab: TabId, to: PaneId, index: usize) -> Vec<TabId> {
        let Some(pane) = self.pane(to) else {
            return Vec::new();
        };
        if self.tab(tab).is_none() {
            return pane.tabs.clone();
        }
        self.placed(pane, tab, index)
    }

    /// Moves `tab` to `index` of pane `to`, counted among that pane's other tabs; past the end
    /// appends.
    pub fn move_tab(&mut self, tab: TabId, to: PaneId, index: usize) -> bool {
        self.edit(|layout| layout.move_now(tab, to, index))
    }

    fn move_now(&mut self, id: TabId, to: PaneId, index: usize) {
        let (Some(from), Some(target), Some(tab)) = (self.pane_of(id), self.pane(to), self.tab(id))
        else {
            return;
        };
        if from.id == to {
            let order = self.placed(from, id, index);
            if order == from.tabs {
                self.activate_in(to, id);
            } else {
                self.place_in(to, id, index);
                self.active_pane = to;
            }
            return;
        }
        let pinned = tab.pinned;
        // The destination already shows this content: that copy is kept, unless the moved tab is
        // the group's, which always survives.
        if let Some(copy) = self.find_in(target.id, &tab.content) {
            if !self.is_group_tab(id) {
                self.remove_tabs(&[id]);
                self.bring_forward(copy);
                return;
            }
            // The destination must stay even if the copy was all it held: the group tab is on
            // its way there.
            self.detach(&[copy]);
            self.tabs.remove(&copy);
        }
        // A preview taken to the other pane is pinned there: each pane has one preview at most,
        // and moving a tab is a deliberate act.
        self.detach(&[id]);
        if !pinned && let Some(tab) = self.tabs.get_mut(&id) {
            tab.pinned = true;
        }
        self.place_in(to, id, index);
        self.active_pane = to;
        self.drop_empty_panes();
    }

    /// Splits the canvas toward `side`, with `tab` alone in the new pane. See
    /// [`Layout::can_split`]; whether the canvas has room is [`split_fits`].
    pub fn split_with(&mut self, tab: TabId, side: Side) -> bool {
        self.edit(|layout| {
            if !layout.can_split(tab) {
                return;
            }
            let pane = PaneId(layout.take_id());
            let at = if side.before() { 0 } else { layout.panes.len() };
            layout.panes.insert(at, Pane::empty(pane));
            layout.split_direction = side.direction();
            layout.move_now(tab, pane, 0);
        })
    }

    /// Sets the first pane's share, within its bounds. A number that is not finite changes
    /// nothing.
    pub fn set_split_ratio(&mut self, ratio: f32) -> bool {
        self.edit(|layout| {
            if ratio.is_finite() {
                layout.split_ratio = clamp_ratio(ratio);
            }
        })
    }

    /// Removes a pane of two with its tabs. Group tabs move to the other pane instead, since only
    /// leaving the call removes them.
    pub fn close_pane(&mut self, pane: PaneId) -> bool {
        self.edit(|layout| layout.close_pane_now(pane))
    }

    fn close_pane_now(&mut self, id: PaneId) {
        if self.panes.len() < 2 {
            return;
        }
        let (Some(closing), Some(other)) = (
            self.pane(id).cloned(),
            self.panes.iter().find(|pane| pane.id != id).cloned(),
        ) else {
            return;
        };
        let (keep, drop): (Vec<TabId>, Vec<TabId>) = closing
            .tabs
            .iter()
            .copied()
            .partition(|&tab| self.is_group_tab(tab));
        // The remaining pane's own copy of an incoming group tab's content goes.
        let copies: Vec<TabId> = keep
            .iter()
            .filter_map(|&tab| self.find_in(other.id, &self.tab(tab)?.content))
            .filter(|&copy| !self.is_group_tab(copy))
            .collect();
        for tab in drop.iter().chain(&copies) {
            self.tabs.remove(tab);
        }
        let mut tabs = keep;
        tabs.extend(other.tabs.iter().filter(|tab| !copies.contains(tab)));
        self.group_first(&mut tabs);
        let gone = |tab: &Option<TabId>| tab.is_some_and(|tab| copies.contains(&tab));
        let active = if gone(&other.active) {
            tabs.first().copied()
        } else {
            other.active
        };
        let preview = if gone(&other.preview) {
            None
        } else {
            other.preview
        };
        self.panes = vec![Pane {
            id: other.id,
            tabs,
            active,
            preview,
        }];
        self.active_pane = other.id;
    }
}
