//! Opening, pinning, activating, closing and reopening tabs, and pruning those whose subject is
//! gone.

use std::collections::BTreeSet;

use super::content::{Content, PaneId, Tab, TabId};
use super::model::{ClosedTab, Layout, MAX_CLOSED, Pane};

impl Layout {
    /// Runs one change, keeps every pane on exactly one home tab or none, and says whether
    /// anything differs.
    pub(super) fn edit(&mut self, change: impl FnOnce(&mut Self)) -> bool {
        let before = self.clone();
        change(self);
        self.settle_home();
        *self != before
    }

    /// A pane left with no tabs gets the home tab as its preview, so the next thing opened takes
    /// that slot, and a pane that gained another tab drops it again. At most one pane can be empty
    /// here: any other has been removed already.
    pub(super) fn settle_home(&mut self) {
        let stale: Vec<TabId> = self
            .panes
            .iter()
            .filter(|pane| pane.tabs.len() > 1)
            .flat_map(|pane| pane.tabs.iter().copied())
            .filter(|&tab| self.is_home(tab))
            .collect();
        if !stale.is_empty() {
            self.remove_tabs(&stale);
        }
        let Some(empty) = self.panes.iter().position(|pane| pane.tabs.is_empty()) else {
            return;
        };
        let id = self.add_tab(Content::ServerTraffic, false);
        if let Some(pane) = self.panes.get_mut(empty) {
            pane.tabs = vec![id];
            pane.active = Some(id);
            pane.preview = Some(id);
        }
    }

    pub(super) fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// A new record, not yet in any strip.
    pub(super) fn add_tab(&mut self, content: Content, pinned: bool) -> TabId {
        let id = TabId(self.take_id());
        self.tabs.insert(
            id,
            Tab {
                id,
                content,
                pinned,
            },
        );
        id
    }

    pub(super) fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.id == id)
    }

    pub(super) fn pane_id_of(&self, tab: TabId) -> Option<PaneId> {
        self.pane_of(tab).map(|pane| pane.id)
    }

    /// `pane`'s tab showing `content`.
    pub(super) fn find_in(&self, pane: PaneId, content: &Content) -> Option<TabId> {
        self.pane(pane)?
            .tabs
            .iter()
            .copied()
            .find(|&tab| self.tab(tab).is_some_and(|tab| &tab.content == content))
    }

    /// Takes `gone` out of the strips, keeping their records. A removed front tab hands over to
    /// the nearest survivor on its right, else on its left.
    pub(super) fn detach(&mut self, gone: &[TabId]) {
        for pane in &mut self.panes {
            if !pane.tabs.iter().any(|tab| gone.contains(tab)) {
                continue;
            }
            if let Some(front) = pane.active
                && gone.contains(&front)
            {
                let at = pane.tabs.iter().position(|&tab| tab == front).unwrap_or(0);
                let (left, right) = pane.tabs.split_at(at);
                pane.active = right
                    .iter()
                    .chain(left.iter().rev())
                    .copied()
                    .find(|tab| !gone.contains(tab));
            }
            pane.tabs.retain(|tab| !gone.contains(tab));
            if pane.preview.is_some_and(|tab| gone.contains(&tab)) {
                pane.preview = None;
            }
        }
    }

    /// An emptied pane goes while another pane remains.
    pub(super) fn drop_empty_panes(&mut self) {
        if self.panes.len() < 2 || self.panes.iter().all(|pane| !pane.tabs.is_empty()) {
            return;
        }
        let active = self.active_pane;
        if self.panes.iter().all(|pane| pane.tabs.is_empty()) {
            self.panes.retain(|pane| pane.id == active);
        } else {
            self.panes.retain(|pane| !pane.tabs.is_empty());
        }
        if self.pane(active).is_none()
            && let Some(first) = self.panes.first()
        {
            self.active_pane = first.id;
        }
    }

    pub(super) fn remove_tabs(&mut self, gone: &[TabId]) {
        self.detach(gone);
        for tab in gone {
            self.tabs.remove(tab);
        }
        self.drop_empty_panes();
    }

    /// Brings `tab`, which is in `pane`, to the front. That closes the pane's preview if it is
    /// another tab: a peek lasts only as long as it is in front.
    pub(super) fn activate_in(&mut self, pane: PaneId, tab: TabId) {
        let preview = self.pane(pane).and_then(|pane| pane.preview);
        if let Some(preview) = preview
            && preview != tab
        {
            self.remove_tabs(&[preview]);
        }
        if let Some(found) = self.pane_mut(pane) {
            found.active = Some(tab);
            self.active_pane = pane;
        }
    }

    pub(super) fn bring_forward(&mut self, tab: TabId) {
        if let Some(pane) = self.pane_id_of(tab) {
            self.activate_in(pane, tab);
        }
    }

    /// Brings forward a tab that is there already for somebody who asks to have it, counting it
    /// when that takes the keyboard to the other pane.
    fn go_to(&mut self, tab: TabId) {
        let from = self.active_pane;
        self.bring_forward(tab);
        if self.active_pane != from {
            self.keyboard_moves = self.keyboard_moves.saturating_add(1);
        }
    }

    pub(super) fn group_count(&self, tabs: &[TabId]) -> usize {
        tabs.iter()
            .take_while(|&&tab| self.is_group_tab(tab))
            .count()
    }

    /// Where a new tab goes in `pane`: right of the front tab but never inside the group.
    fn insert_index(&self, pane: &Pane) -> usize {
        match pane.tabs.iter().position(|&tab| Some(tab) == pane.active) {
            Some(at) => (at + 1).max(self.group_count(&pane.tabs)),
            None => pane.tabs.len(),
        }
    }

    /// Opens `content` in `pane`, or the active pane. A pane already holding it brings that tab
    /// forward; otherwise it takes the preview's slot, or a new preview tab. `pinned` pins what
    /// was opened. A Streams tab belongs to the connected group only, so opening one brings the
    /// group's forward and does nothing for another channel.
    ///
    /// An activity is always pinned, and gone to wherever its one tab is.
    ///
    /// With no pane named, what the other pane holds and the active one does not is gone to there
    /// instead of being opened a second time; naming the pane is how a second copy is asked for.
    pub fn open(&mut self, content: Content, pane: Option<PaneId>, pinned: bool) -> bool {
        self.edit(|layout| layout.open_now(content, pane, pinned))
    }

    fn open_now(&mut self, content: Content, pane: Option<PaneId>, pinned: bool) {
        let activity = matches!(content, Content::Activity(_));
        if activity && let Some(there) = self.find(&content) {
            self.go_to(there);
            return;
        }
        // A preview goes when another tab is chosen, and that would leave the room.
        let pinned = pinned || activity;
        if let Content::Streams(channel) = &content {
            if let Some(group) = &self.connected
                && group.channel == *channel
            {
                self.bring_forward(group.streams);
            }
            return;
        }
        if pane.is_none()
            && self.find_in(self.active_pane, &content).is_none()
            && let Some(there) = self
                .panes
                .iter()
                .find_map(|pane| self.find_in(pane.id, &content))
        {
            self.go_to(there);
            if pinned {
                self.pin_now(there);
            }
            return;
        }
        let Some(pane) = self.pane(pane.unwrap_or(self.active_pane)).cloned() else {
            return;
        };
        let id = if let Some(id) = self.find_in(pane.id, &content) {
            self.activate_in(pane.id, id);
            id
        } else if let Some(id) = pane.preview {
            if let Some(tab) = self.tabs.get_mut(&id) {
                tab.content = content;
            }
            self.activate_in(pane.id, id);
            id
        } else {
            let at = self.insert_index(&pane);
            let id = self.add_tab(content, false);
            if let Some(found) = self.pane_mut(pane.id) {
                found.tabs.insert(at, id);
                found.active = Some(id);
                found.preview = Some(id);
                self.active_pane = pane.id;
            }
            id
        };
        if pinned {
            self.pin_now(id);
        }
    }

    pub fn pin(&mut self, tab: TabId) -> bool {
        self.edit(|layout| layout.pin_now(tab))
    }

    fn pin_now(&mut self, id: TabId) {
        match self.tabs.get_mut(&id) {
            Some(tab) if !tab.pinned => tab.pinned = true,
            _ => return,
        }
        if let Some(pane) = self.panes.iter_mut().find(|pane| pane.tabs.contains(&id)) {
            pane.preview = None;
        }
    }

    /// Makes a pinned tab its pane's preview, closing the preview there was.
    pub fn unpin(&mut self, tab: TabId) -> bool {
        self.edit(|layout| layout.unpin_now(tab))
    }

    fn unpin_now(&mut self, id: TabId) {
        if !self.tab(id).is_some_and(|tab| tab.pinned) || !self.can_unpin(id) {
            return;
        }
        if let Some(old) = self.pane_of(id).and_then(|pane| pane.preview)
            && old != id
        {
            self.remove_tabs(&[old]);
        }
        if let Some(tab) = self.tabs.get_mut(&id) {
            tab.pinned = false;
        }
        if let Some(pane) = self.panes.iter_mut().find(|pane| pane.tabs.contains(&id)) {
            pane.preview = Some(id);
        }
    }

    /// Brings a tab to the front and makes its pane the active one.
    pub fn activate(&mut self, tab: TabId) -> bool {
        self.edit(|layout| layout.bring_forward(tab))
    }

    /// A press anywhere in a pane makes it the active one.
    pub fn focus_pane(&mut self, pane: PaneId) -> bool {
        if pane == self.active_pane {
            return false;
        }
        match self.pane(pane).and_then(|pane| pane.active) {
            Some(tab) => self.activate(tab),
            None => false,
        }
    }

    /// A user's close: removes the tabs and remembers them in strip order, each with its index at
    /// the moment it goes, so reopening them last first puts every one back where it was. That of
    /// an activity is not remembered: closing it left the room.
    fn close_tabs(&mut self, gone: &[TabId]) {
        let mut entries = Vec::new();
        let mut any = false;
        for pane in &self.panes {
            let mut removed = 0;
            for (index, id) in pane.tabs.iter().enumerate() {
                if !gone.contains(id) {
                    continue;
                }
                any = true;
                if let Some(tab) = self
                    .tab(*id)
                    .filter(|tab| !matches!(tab.content, Content::Activity(_)))
                {
                    entries.push(ClosedTab {
                        content: tab.content.clone(),
                        pane: pane.id,
                        index: index - removed,
                    });
                }
                removed += 1;
            }
        }
        if !any {
            return;
        }
        self.remove_tabs(gone);
        self.closed.extend(entries);
        let excess = self.closed.len().saturating_sub(MAX_CLOSED);
        self.closed.drain(..excess);
    }

    /// Closes one tab. A group tab and the lone home tab stay.
    pub fn close(&mut self, tab: TabId) -> bool {
        self.edit(|layout| {
            if layout.can_close(tab) {
                layout.close_tabs(&[tab]);
            }
        })
    }

    /// Closes the other tabs of `tab`'s pane, the group's excepted, and brings `tab` forward.
    pub fn close_others(&mut self, tab: TabId) -> bool {
        self.edit(|layout| {
            let Some(pane) = layout.pane_of(tab) else {
                return;
            };
            let gone: Vec<TabId> = pane
                .tabs
                .iter()
                .copied()
                .filter(|&other| other != tab && !layout.is_group_tab(other))
                .collect();
            layout.close_tabs(&gone);
            layout.bring_forward(tab);
        })
    }

    /// Closes the tabs right of `tab`, the group's excepted.
    pub fn close_to_right(&mut self, tab: TabId) -> bool {
        self.edit(|layout| {
            let Some(pane) = layout.pane_of(tab) else {
                return;
            };
            let gone: Vec<TabId> = pane
                .tabs
                .iter()
                .copied()
                .skip_while(|&other| other != tab)
                .skip(1)
                .filter(|&other| !layout.is_group_tab(other))
                .collect();
            layout.close_tabs(&gone);
        })
    }

    /// Brings back the most recently closed tab whose content `exists` accepts, forgetting every
    /// entry it skips. Content that is open already is brought forward where it is; otherwise it
    /// returns pinned at its old place, or right of the active tab when its pane is gone.
    pub fn reopen(&mut self, exists: impl Fn(&Content) -> bool) -> bool {
        self.edit(|layout| layout.reopen_now(&exists))
    }

    fn reopen_now(&mut self, exists: &dyn Fn(&Content) -> bool) {
        let Some(at) = self
            .closed
            .iter()
            .rposition(|closed| exists(&closed.content))
        else {
            self.closed.clear();
            return;
        };
        let Some(entry) = self.closed.get(at).cloned() else {
            return;
        };
        self.closed.truncate(at);
        let saved = self.pane(entry.pane).map(|pane| pane.id);
        let others = self
            .panes
            .iter()
            .map(|pane| pane.id)
            .filter(|&id| Some(id) != saved);
        let found = saved
            .into_iter()
            .chain(others)
            .find_map(|pane| Some((pane, self.find_in(pane, &entry.content)?)));
        if let Some((_, tab)) = found {
            self.go_to(tab);
            return;
        }
        let Some(pane) = self.pane(saved.unwrap_or(self.active_pane)).cloned() else {
            return;
        };
        let index = match saved {
            Some(_) => entry.index,
            None => self.insert_index(&pane),
        };
        let id = self.add_tab(entry.content, true);
        self.place_in(pane.id, id, index);
        self.active_pane = pane.id;
    }

    /// Drops every tab but the group's whose content `gone` accepts. With `land_on_first` (the
    /// first prune after a restore) a pane whose front tab went lands on its first remaining tab
    /// instead of a neighbour.
    pub fn prune(&mut self, gone: impl Fn(&Content) -> bool, land_on_first: bool) -> bool {
        self.edit(|layout| {
            let ids: Vec<TabId> = layout
                .tabs
                .values()
                .filter(|tab| !layout.is_group_tab(tab.id) && gone(&tab.content))
                .map(|tab| tab.id)
                .collect();
            if ids.is_empty() {
                return;
            }
            let lost: BTreeSet<PaneId> = layout
                .panes
                .iter()
                .filter(|pane| pane.active.is_some_and(|tab| ids.contains(&tab)))
                .map(|pane| pane.id)
                .collect();
            layout.remove_tabs(&ids);
            if !land_on_first {
                return;
            }
            for id in lost {
                let Some(pane) = layout.pane(id) else {
                    continue;
                };
                let first = pane
                    .tabs
                    .iter()
                    .copied()
                    .find(|&tab| !layout.is_group_tab(tab))
                    .or_else(|| pane.tabs.first().copied());
                if let (Some(first), Some(pane)) = (first, layout.pane_mut(id)) {
                    pane.active = Some(first);
                }
            }
        })
    }

    /// Back to the layout a new connection starts with.
    pub fn reset(&mut self) -> bool {
        // The count only grows, so that a view can tell a new move from one it has seen.
        let keyboard_moves = self.keyboard_moves;
        let before = std::mem::take(self);
        self.keyboard_moves = keyboard_moves;
        *self != before
    }
}
