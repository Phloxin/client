//! The items of a tab's right-click menu.

use super::arrange::split_fits;
use super::content::{Content, TabId};
use super::model::{Layout, Side};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuItem {
    Pin,
    Unpin,
    Close,
    CloseOthers,
    CloseToRight,
    Reopen,
    SplitRight,
    SplitDown,
    /// The group's tabs only: leave the call.
    LeaveCall,
}

impl Layout {
    /// What `tab`'s menu offers, in order, on a canvas of `width` by `height`. `exists` says which
    /// closed tabs can still come back. Empty for a tab there is none of.
    pub fn tab_menu(
        &self,
        tab: TabId,
        width: f32,
        height: f32,
        exists: impl Fn(&Content) -> bool,
    ) -> Vec<TabMenuItem> {
        let Some(found) = self.tab(tab) else {
            return Vec::new();
        };
        let group = self.is_group_tab(tab);
        let split = |side| self.can_split(tab) && split_fits(side, width, height);
        let pin = if found.pinned {
            TabMenuItem::Unpin
        } else {
            TabMenuItem::Pin
        };
        [
            (self.can_unpin(tab), pin),
            (self.can_close(tab), TabMenuItem::Close),
            (true, TabMenuItem::CloseOthers),
            (true, TabMenuItem::CloseToRight),
            (self.can_reopen(exists), TabMenuItem::Reopen),
            (split(Side::Right), TabMenuItem::SplitRight),
            (split(Side::Bottom), TabMenuItem::SplitDown),
            (group, TabMenuItem::LeaveCall),
        ]
        .into_iter()
        .filter_map(|(offered, item)| offered.then_some(item))
        .collect()
    }
}
