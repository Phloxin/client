//! Which pane owns the video stage. There is one call at most, and its tiles are mounted in one
//! place at most.

use pylon_call_api::ChannelId;

use super::content::{Content, PaneId};
use super::model::{Layout, Pane};

/// The channel the call is in.
#[derive(Debug, Clone, Copy)]
pub struct StageCall<'a> {
    pub channel: &'a ChannelId,
    /// A direct call, whose chat tab has a call bar that can hold the stage.
    pub direct: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StageInput<'a> {
    pub call: Option<StageCall<'a>>,
    /// The direct call's bar is in its expanded, stage form.
    pub call_bar_expanded: bool,
    /// The stage's own fullscreen is on, or its theatre mode.
    pub stage_only: bool,
    /// The stage is open in its own pop-out window.
    pub popped_out: bool,
}

/// Where the stage is mounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageOwner {
    /// Open in a separate pop-out window.
    PoppedOut,
    /// Alone in the whole window.
    StageOnly,
    /// As this pane's view, its Streams tab being in front.
    Streams(PaneId),
    /// Inline above the feed, in the call bar of this pane's chat.
    CallBar(PaneId),
}

impl Layout {
    /// The one place the stage is mounted, if any. A call bar anywhere else is slim. Whether
    /// something covers the panes (the settings, a minimised window) is the caller's to add.
    pub fn stage_owner(&self, input: StageInput<'_>) -> Option<StageOwner> {
        let call = input.call?;
        if input.popped_out {
            return Some(StageOwner::PoppedOut);
        }
        if input.stage_only {
            return Some(StageOwner::StageOnly);
        }
        let front = |pane: &Pane| self.front_tab(pane).map(|tab| &tab.content);
        if let Some(pane) = self
            .panes
            .iter()
            .find(|pane| matches!(front(pane), Some(Content::Streams(_))))
        {
            return Some(StageOwner::Streams(pane.id));
        }
        if !(call.direct && input.call_bar_expanded) {
            return None;
        }
        let showing: Vec<&Pane> = self
            .panes
            .iter()
            .filter(|pane| {
                matches!(front(pane), Some(Content::Chat(channel)) if channel == call.channel)
            })
            .collect();
        // Both panes can have the call's chat in front, one of them a copy of the group's tab:
        // the group's own wins.
        let group_chat = self.connected.as_ref().map(|group| group.chat);
        showing
            .iter()
            .find(|pane| pane.active == group_chat)
            .or_else(|| showing.first())
            .map(|pane| StageOwner::CallBar(pane.id))
    }
}
