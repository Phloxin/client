//! The connected group: joining, switching and leaving the call's channel.

use pylon_call_api::ChannelId;

use super::content::{Content, TabId};
use super::model::{Connected, GroupTab, Layout};

impl Layout {
    /// Installs, moves to another channel, or removes the connected group, after the channel the
    /// call is in. Joining lands on the group's Chat only when the channel's chat was in front or
    /// the pane showed nothing but the home tab; `focus` lands on that group tab regardless.
    pub fn set_connected(&mut self, channel: Option<&ChannelId>, focus: Option<GroupTab>) -> bool {
        self.edit(|layout| layout.set_connected_now(channel, focus))
    }

    pub(super) fn set_connected_now(
        &mut self,
        channel: Option<&ChannelId>,
        focus: Option<GroupTab>,
    ) {
        match (self.connected.clone(), channel) {
            (None, None) => {}
            (Some(group), None) => self.leave_group(&group),
            (None, Some(channel)) => self.join_group(channel, focus),
            (Some(group), Some(channel)) => {
                if group.channel != *channel {
                    self.switch_group(&group, channel);
                }
                if let Some(which) = focus {
                    self.bring_forward(group.tab(which));
                }
            }
        }
    }

    fn join_group(&mut self, channel: &ChannelId, focus: Option<GroupTab>) {
        let Some(pane) = self.active_pane().cloned() else {
            return;
        };
        let content = Content::Chat(channel.clone());
        // The channel's chat, if the pane holds it, goes into the group.
        let fold = self.find_in(pane.id, &content);
        let restore_pinned = fold
            .and_then(|tab| self.tab(tab))
            .is_some_and(|tab| tab.pinned);
        let land_on_chat = pane
            .active
            .is_none_or(|front| Some(front) == fold || self.is_home_tab(front));
        let chat = match fold {
            Some(tab) => tab,
            None => self.add_tab(content, true),
        };
        if let Some(tab) = self.tabs.get_mut(&chat) {
            tab.pinned = true;
        }
        let streams = self.add_tab(Content::Streams(channel.clone()), true);
        let group = Connected {
            channel: channel.clone(),
            chat,
            streams,
            restore_pinned,
        };
        let active = match focus {
            Some(which) => Some(group.tab(which)),
            None if land_on_chat => Some(chat),
            None => pane.active,
        };
        self.connected = Some(group);
        let mut tabs: Vec<TabId> = vec![chat, streams];
        tabs.extend(pane.tabs.iter().filter(|&&tab| tab != chat));
        if let Some(found) = self.pane_mut(pane.id) {
            found.tabs = tabs;
            found.active = active;
            if found.preview == Some(chat) {
                found.preview = None;
            }
            self.active_pane = pane.id;
        }
    }

    /// The two group tabs change channel where they are.
    fn switch_group(&mut self, group: &Connected, channel: &ChannelId) {
        let Some(pane) = self.pane_of(group.chat).cloned() else {
            return;
        };
        let content = Content::Chat(channel.clone());
        let copy = self
            .find_in(pane.id, &content)
            .filter(|&tab| tab != group.chat);
        let copy_in_front = copy.is_some() && pane.active == copy;
        let restore_pinned = copy
            .and_then(|tab| self.tab(tab))
            .is_some_and(|tab| tab.pinned);
        if let Some(tab) = self.tabs.get_mut(&group.chat) {
            tab.content = content;
        }
        if let Some(tab) = self.tabs.get_mut(&group.streams) {
            tab.content = Content::Streams(channel.clone());
        }
        // A pinned tab of the channel being left survives the visit, right after the group.
        if group.restore_pinned {
            let id = self.add_tab(Content::Chat(group.channel.clone()), true);
            let at = self.group_count(&pane.tabs);
            if let Some(found) = self.pane_mut(pane.id) {
                found.tabs.insert(at, id);
            }
        }
        self.connected = Some(Connected {
            channel: channel.clone(),
            restore_pinned,
            ..*group
        });
        if let Some(copy) = copy {
            self.remove_tabs(&[copy]);
        }
        if copy_in_front {
            self.bring_forward(group.chat);
        }
    }

    /// Streams goes. Chat stays: pinned if it was before the join, else as its pane's preview,
    /// replacing any other preview there.
    fn leave_group(&mut self, group: &Connected) {
        self.remove_tabs(&[group.streams]);
        self.connected = None;
        if group.restore_pinned {
            return;
        }
        if let Some(old) = self.pane_of(group.chat).and_then(|pane| pane.preview) {
            self.remove_tabs(&[old]);
        }
        if let Some(tab) = self.tabs.get_mut(&group.chat) {
            tab.pinned = false;
        }
        if let Some(pane) = self
            .panes
            .iter_mut()
            .find(|pane| pane.tabs.contains(&group.chat))
        {
            pane.preview = Some(group.chat);
        }
    }
}
