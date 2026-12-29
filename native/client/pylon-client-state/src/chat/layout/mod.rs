//! The content canvas as plain data: one or two panes of tabs, each pane with a preview slot,
//! plus the connected group (the Chat and Streams tabs of the channel the call is in). Also the
//! rules that only need that layout: the in-app shortcuts, what Escape closes, and which pane owns
//! the video stage.
//!
//! Invariants of [`Layout`], kept by every operation: at most two panes; every pane has tabs and an
//! active one (an empty pane shows the home tab, the server's traffic); a tab is unpinned exactly
//! when it is its pane's preview; no pane holds the same content twice; the group tabs lead their
//! pane, Chat before Streams, and only leaving the call removes them; an activity room has one tab at
//! most, which is pinned.

mod arrange;
mod content;
mod edit;
mod escape;
mod group;
mod menu;
mod model;
mod saved;
mod shortcuts;
mod stage;

pub use arrange::{DRAG_THRESHOLD, EDGE_ZONE, divider_ratio, edge_drop, split_fits};
pub use content::{Content, PaneId, Tab, TabId, TabKind};
pub use escape::{EscapeStep, OpenLayers, escape_step};
pub use menu::TabMenuItem;
pub use model::{
    ClosedTab, Connected, GroupTab, Layout, MAX_CLOSED, MAX_PANES, MAX_SPLIT_RATIO,
    MIN_PANE_HEIGHT, MIN_PANE_WIDTH, MIN_SPLIT_RATIO, Pane, Side, SplitDirection,
};
pub use saved::{SavedLayout, SavedLayouts, SavedPane};
pub use shortcuts::{AppShortcut, Focus, resolve_shortcut, shortcut_conflicts};
pub use stage::{StageCall, StageInput, StageOwner};

#[cfg(test)]
mod tests;
