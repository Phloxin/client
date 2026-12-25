//! The layout and everything that can be asked of it without changing it.

use std::collections::{BTreeMap, BTreeSet};

use pylon_call_api::ChannelId;
use pylon_chat_api::RoomId;

use super::content::{Content, PaneId, Tab, TabId};

pub const MAX_PANES: usize = 2;
pub const MIN_SPLIT_RATIO: f32 = 0.25;
pub const MAX_SPLIT_RATIO: f32 = 0.75;
/// How many closed tabs are remembered for reopening.
pub const MAX_CLOSED: usize = 20;
/// A pane is never squeezed below these, so a split needs room for two.
pub const MIN_PANE_WIDTH: f32 = 320.0;
pub const MIN_PANE_HEIGHT: f32 = 240.0;

/// How two panes share the canvas: side by side, or one above the other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SplitDirection {
    #[default]
    Row,
    Column,
}

/// The edge of the canvas a split goes toward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn direction(self) -> SplitDirection {
        match self {
            Self::Left | Self::Right => SplitDirection::Row,
            Self::Top | Self::Bottom => SplitDirection::Column,
        }
    }

    /// Whether the new pane comes first.
    pub(super) fn before(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

/// The two tabs of the connected group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupTab {
    Chat,
    Streams,
}

/// The connected group, present while in a voice channel or a direct call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connected {
    pub channel: ChannelId,
    pub chat: TabId,
    pub streams: TabId,
    /// The channel's Chat tab was pinned before it went into the group, so it stays pinned after.
    pub restore_pinned: bool,
}

impl Connected {
    pub fn tab(&self, which: GroupTab) -> TabId {
        match which {
            GroupTab::Chat => self.chat,
            GroupTab::Streams => self.streams,
        }
    }
}

/// A tab the user closed, with where it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTab {
    pub content: Content,
    pub pane: PaneId,
    pub index: usize,
}

/// One pane: a strip of tabs and the view of its active one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    pub id: PaneId,
    /// In strip order.
    pub tabs: Vec<TabId>,
    /// The tab in front. A pane of a [`Layout`] always has one.
    pub active: Option<TabId>,
    pub preview: Option<TabId>,
}

impl Pane {
    pub(super) fn empty(id: PaneId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            active: None,
            preview: None,
        }
    }
}

/// The panes and tabs. Every operation that changes it says whether it did.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub(super) panes: Vec<Pane>,
    pub(super) split_direction: SplitDirection,
    pub(super) split_ratio: f32,
    pub(super) active_pane: PaneId,
    pub(super) tabs: BTreeMap<TabId, Tab>,
    pub(super) connected: Option<Connected>,
    /// Most recent last. Never saved.
    pub(super) closed: Vec<ClosedTab>,
    /// The number the next tab or pane takes.
    pub(super) next_id: u64,
    /// See [`Layout::keyboard_moves`].
    pub(super) keyboard_moves: u64,
}

impl Default for Layout {
    fn default() -> Self {
        Self::new()
    }
}

impl Layout {
    /// One pane on its home tab, nothing connected.
    pub fn new() -> Self {
        let first = PaneId(1);
        let mut layout = Self {
            panes: vec![Pane::empty(first)],
            split_direction: SplitDirection::Row,
            split_ratio: 0.5,
            active_pane: first,
            tabs: BTreeMap::new(),
            connected: None,
            closed: Vec::new(),
            next_id: 2,
            keyboard_moves: 0,
        };
        layout.settle_home();
        layout
    }

    /// In layout order: left to right, or top to bottom.
    pub fn panes(&self) -> &[Pane] {
        &self.panes
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    pub fn active_pane_id(&self) -> PaneId {
        self.active_pane
    }

    /// The pane that things opened from outside the panes go into.
    pub fn active_pane(&self) -> Option<&Pane> {
        self.pane(self.active_pane)
    }

    /// How often opening something has taken the keyboard over to the pane that already had it.
    /// What was in front there gets no new view, so this is what tells the view there is to take
    /// the keyboard. A press in a pane does not count: the press itself says where the keys go.
    pub fn keyboard_moves(&self) -> u64 {
        self.keyboard_moves
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.get(&id)
    }

    /// The active pane's tab in front.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.front_tab(self.active_pane()?)
    }

    /// `pane`'s tab in front.
    pub fn front_tab(&self, pane: &Pane) -> Option<&Tab> {
        self.tab(pane.active?)
    }

    /// A tab with this content, in whichever pane.
    pub fn find(&self, content: &Content) -> Option<TabId> {
        let mut tabs = self.panes.iter().flat_map(|pane| &pane.tabs).copied();
        tabs.find(|&tab| self.tab(tab).is_some_and(|tab| &tab.content == content))
    }

    /// The activity rooms that have a tab.
    pub fn activity_rooms(&self) -> BTreeSet<RoomId> {
        let tabs = self.tabs.values();
        tabs.filter_map(|tab| match &tab.content {
            Content::Activity(room) => Some(room.clone()),
            _ => None,
        })
        .collect()
    }

    pub fn connected(&self) -> Option<&Connected> {
        self.connected.as_ref()
    }

    /// The closed tabs that can come back, most recent last.
    pub fn closed(&self) -> &[ClosedTab] {
        &self.closed
    }

    pub fn split_direction(&self) -> SplitDirection {
        self.split_direction
    }

    /// The first pane's share of the canvas.
    pub fn split_ratio(&self) -> f32 {
        self.split_ratio
    }

    pub fn pane_of(&self, tab: TabId) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.tabs.contains(&tab))
    }

    pub fn is_group_tab(&self, tab: TabId) -> bool {
        self.connected
            .as_ref()
            .is_some_and(|group| group.chat == tab || group.streams == tab)
    }

    /// An unpinned traffic tab: what a pane shows when nothing else is open in it. Pinning one is
    /// what keeps it beside other tabs.
    pub(super) fn is_home(&self, tab: TabId) -> bool {
        self.tab(tab)
            .is_some_and(|tab| tab.content == Content::ServerTraffic && !tab.pinned)
    }

    /// Whether `tab` is the home tab standing alone in its pane, which closing cannot remove.
    pub fn is_home_tab(&self, tab: TabId) -> bool {
        self.is_home(tab) && self.pane_of(tab).is_some_and(|pane| pane.tabs.len() == 1)
    }

    /// Whether the user can close this one tab: not a group tab, not the lone home tab.
    pub fn can_close(&self, tab: TabId) -> bool {
        self.tab(tab).is_some() && !self.is_group_tab(tab) && !self.is_home_tab(tab)
    }

    /// Whether a tab can be a preview: not a group tab, nor an activity's.
    pub fn can_unpin(&self, tab: TabId) -> bool {
        !self.is_group_tab(tab)
            && self
                .tab(tab)
                .is_some_and(|tab| !matches!(tab.content, Content::Activity(_)))
    }

    /// Whether `tab` can split off into a second pane: there is only one and the tab is not its
    /// last, since an emptied pane would be removed.
    pub fn can_split(&self, tab: TabId) -> bool {
        self.panes.len() < MAX_PANES && self.pane_of(tab).is_some_and(|pane| pane.tabs.len() >= 2)
    }

    /// The channels the panes have in front, to light their rows: each pane's active chat or files
    /// tab, leaving out the chat of the `joined` channel. A tab open in the background does not
    /// count.
    pub fn visible_channels(&self, joined: Option<&ChannelId>) -> BTreeSet<ChannelId> {
        self.panes
            .iter()
            .filter_map(|pane| match &self.front_tab(pane)?.content {
                Content::Chat(channel) if Some(channel) != joined => Some(channel.clone()),
                Content::Files(channel) => Some(channel.clone()),
                _ => None,
            })
            .collect()
    }

    /// The tab `delta` places from the active pane's front tab, wrapping.
    pub fn cycle_target(&self, delta: isize) -> Option<TabId> {
        let pane = self.active_pane()?;
        let at = pane.tabs.iter().position(|&tab| Some(tab) == pane.active)?;
        let count = isize::try_from(pane.tabs.len()).ok()?;
        let to = isize::try_from(at).ok()?.checked_add(delta % count)?;
        pane.tabs.get(to.rem_euclid(count).unsigned_abs()).copied()
    }

    /// The active pane's tab at `index`, counted from 0.
    pub fn tab_at(&self, index: usize) -> Option<TabId> {
        self.active_pane()?.tabs.get(index).copied()
    }

    pub fn last_tab(&self) -> Option<TabId> {
        self.active_pane()?.tabs.last().copied()
    }

    /// Whether some closed tab's content is still accepted by `exists`.
    pub fn can_reopen(&self, exists: impl Fn(&Content) -> bool) -> bool {
        self.closed.iter().any(|closed| exists(&closed.content))
    }

    /// The active pane's front tab when it is a preview that can be closed.
    pub fn closable_preview(&self) -> Option<TabId> {
        let pane = self.active_pane()?;
        let front = pane.active?;
        (pane.preview == Some(front) && self.can_close(front)).then_some(front)
    }

    /// Whether the active pane has the call's video stage in front.
    pub fn active_shows_streams(&self) -> bool {
        self.active_tab()
            .is_some_and(|tab| matches!(tab.content, Content::Streams(_)))
    }
}
