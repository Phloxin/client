//! Where activities and videos of the chat are shown: in their place, in a window of their own, or
//! filling a window that is fullscreen.

use pylon_activities_api::RoomId;
use pylon_chat_api::{ChannelId, Embed, MessageId};

use crate::chat::layout::{Content, PaneId, TabId};
use crate::embeds::youtube_id;
use crate::{Changed, ClientModel};

use super::{EmbedKey, RoomSession};

/// One playing of a video of the chat. It is the same in the message and in the window it is
/// popped out to: the player goes along.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlayerId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PopoutId(pub u64);

/// The video that plays in its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineVideo {
    pub player: PlayerId,
    /// The tab it plays in. The same chat in another one has only the picture.
    pub pane: PaneId,
    pub tab: TabId,
    pub embed: EmbedKey,
    pub video_id: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopoutTarget {
    Activity(RoomId),
    YouTube {
        video_id: String,
        title: Option<String>,
        /// Where it was played from.
        origin_channel: ChannelId,
    },
}

/// A window beside the main one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popout {
    pub target: PopoutTarget,
    /// The player a video came with.
    pub player: Option<PlayerId>,
}

/// A window something can be fullscreen in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostWindow {
    Main,
    Popout(PopoutId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullscreenTarget {
    /// In whichever window the room is.
    Activity(RoomId),
    InlineYouTube,
    PopoutYouTube(PopoutId),
}

impl ClientModel {
    // ── The video in the chat ──────────────────────────────────────────────

    pub(super) fn play_inline(&mut self, pane: PaneId, embed: EmbedKey) {
        let layout = &self.chat.layout;
        let front = layout.pane(pane).and_then(|pane| layout.front_tab(pane));
        let shows = Content::Chat(embed.channel.clone());
        let Some(tab) = front.filter(|tab| tab.content == shows).map(|tab| tab.id) else {
            return;
        };
        let Some((video_id, title)) = self.video_of(&embed) else {
            return;
        };
        let playing = self.activities.inline.as_ref();
        if playing.is_some_and(|playing| playing.tab == tab && playing.embed == embed) {
            return;
        }
        self.stop_inline();
        let player = PlayerId(self.activities.take_id());
        self.activities.inline = Some(InlineVideo {
            player,
            pane,
            tab,
            embed,
            video_id,
            title,
        });
        self.chat.mark(Changed::ACTIVITIES);
    }

    pub(super) fn stop_inline(&mut self) {
        if self.activities.inline.take().is_some() {
            // The next one is not to be fullscreen because this one was.
            if self.activities.fullscreen.get(&HostWindow::Main)
                == Some(&FullscreenTarget::InlineYouTube)
            {
                self.leave_activity_fullscreen(HostWindow::Main);
            }
            self.chat.mark(Changed::ACTIVITIES);
        }
    }

    pub(crate) fn inline_message_deleted(&mut self, channel: &ChannelId, message: &MessageId) {
        let inline = self.activities.inline.as_ref();
        if inline.is_some_and(|i| i.embed.channel == *channel && i.embed.message == *message) {
            self.stop_inline();
        }
    }

    /// A message has these link previews now: the video plays on while one of them is about it.
    pub(crate) fn inline_message_edited(
        &mut self,
        channel: &ChannelId,
        message: &MessageId,
        embeds: &[Embed],
    ) {
        let Some(inline) = &mut self.activities.inline else {
            return;
        };
        if inline.embed.channel != *channel || inline.embed.message != *message {
            return;
        }
        let is_it = |embed: &Embed| {
            let id = embed.url.as_deref().and_then(youtube_id);
            id.as_ref() == Some(&inline.video_id)
        };
        if embeds.get(inline.embed.index).is_some_and(is_it) {
            return;
        }
        match embeds.iter().position(is_it) {
            Some(index) => {
                inline.embed.index = index;
                self.chat.mark(Changed::ACTIVITIES);
            }
            None => self.stop_inline(),
        }
    }

    /// The video ends once its chat is not in front of its pane any more. Scrolling its message out
    /// of sight, or out of what is loaded, does not end it.
    pub(super) fn follow_inline(&mut self) {
        // An edit made while we were away comes with a page of messages.
        if self.chat.messages_changed
            && let Some(embed) = self.activities.inline.as_ref().map(|i| i.embed.clone())
        {
            let window = self.chat.messages.window(&embed.channel);
            if let Some(embeds) = window.message(&embed.message).map(|m| m.embeds.clone()) {
                self.inline_message_edited(&embed.channel, &embed.message, &embeds);
            }
        }
        let Some(inline) = &self.activities.inline else {
            return;
        };
        let layout = &self.chat.layout;
        // A tab may be moved to the other pane, or be replaced by the call's own of that channel.
        let pane = layout
            .pane_of(inline.tab)
            .or_else(|| layout.pane(inline.pane));
        let shows = Content::Chat(inline.embed.channel.clone());
        let front = pane
            .and_then(|pane| Some((pane.id, layout.front_tab(pane)?)))
            .filter(|(_, tab)| tab.content == shows)
            .map(|(pane, tab)| (pane, tab.id));
        match front {
            None => self.stop_inline(),
            Some(now) if now == (inline.pane, inline.tab) => {}
            Some((pane, tab)) => {
                if let Some(inline) = &mut self.activities.inline {
                    (inline.pane, inline.tab) = (pane, tab);
                }
                self.chat.mark(Changed::ACTIVITIES);
            }
        }
    }

    // ── Windows ────────────────────────────────────────────────────────────

    fn add_popout(&mut self, target: PopoutTarget, player: Option<PlayerId>) {
        let id = PopoutId(self.activities.take_id());
        let popout = Popout { target, player };
        self.activities.popouts.insert(id, popout);
        self.chat.mark(Changed::ACTIVITIES);
    }

    pub(super) fn pop_out_room(&mut self, room: RoomId) {
        if self
            .activities
            .sessions
            .get(&room)
            .is_some_and(|session| !session.is_over())
            && self.activities.popout_of(&room).is_none()
        {
            self.add_popout(PopoutTarget::Activity(room), None);
        }
    }

    pub(super) fn pop_out_inline(&mut self) {
        let Some(inline) = self.activities.inline.clone() else {
            return;
        };
        self.stop_inline();
        let target = PopoutTarget::YouTube {
            video_id: inline.video_id,
            title: inline.title,
            origin_channel: inline.embed.channel,
        };
        self.add_popout(target, Some(inline.player));
    }

    /// Closes a window. An activity is in its tab again, where it goes on; a video is over.
    pub(super) fn close_popout(&mut self, id: PopoutId) {
        if self.activities.popouts.remove(&id).is_some() {
            self.chat.mark(Changed::ACTIVITIES);
        }
    }

    pub(super) fn bring_back(&mut self, id: PopoutId) {
        let popout = self.activities.popouts.get(&id);
        let Some(PopoutTarget::Activity(room)) = popout.map(|popout| popout.target.clone()) else {
            return;
        };
        self.close_popout(id);
        // The tab is there, so this only goes to it.
        self.join_room(&room);
    }

    /// The windows of rooms we are not in go, and so does the fullscreen of what is not shown.
    pub(super) fn follow_windows(&mut self) {
        let activities = &mut self.activities;
        let before = activities.popouts.len();
        activities.popouts.retain(|_, popout| match &popout.target {
            PopoutTarget::Activity(room) => activities.sessions.contains_key(room),
            PopoutTarget::YouTube { .. } => true,
        });
        if activities.popouts.len() != before {
            self.chat.mark(Changed::ACTIVITIES);
        }
        let targets = self.activities.fullscreen.iter();
        let ended: Vec<HostWindow> = targets
            .filter(|(window, target)| self.window_of(target) != Some(**window))
            .map(|(window, _)| *window)
            .collect();
        for window in ended {
            self.leave_activity_fullscreen(window);
        }
    }

    // ── Fullscreen ─────────────────────────────────────────────────────────

    /// Whether a room's tab is in front of a pane.
    fn is_in_front(&self, room: &RoomId) -> bool {
        let layout = &self.chat.layout;
        let mut fronts = layout.panes().iter().filter_map(|p| layout.front_tab(p));
        fronts.any(|tab| matches!(&tab.content, Content::Activity(front) if front == room))
    }

    /// The window that shows something which can be fullscreen now.
    fn window_of(&self, target: &FullscreenTarget) -> Option<HostWindow> {
        let activities = &self.activities;
        match target {
            FullscreenTarget::Activity(room) => {
                if activities.sessions.get(room)?.is_over() {
                    return None;
                }
                match activities.popout_of(room) {
                    Some(popout) => Some(HostWindow::Popout(popout)),
                    None => self.is_in_front(room).then_some(HostWindow::Main),
                }
            }
            FullscreenTarget::InlineYouTube => activities.inline.as_ref().map(|_| HostWindow::Main),
            FullscreenTarget::PopoutYouTube(id) => activities
                .popouts
                .get(id)
                .filter(|popout| matches!(popout.target, PopoutTarget::YouTube { .. }))
                .map(|_| HostWindow::Popout(*id)),
        }
    }

    pub(super) fn toggle_fullscreen_of(&mut self, target: FullscreenTarget) {
        let Some(window) = self.window_of(&target) else {
            return;
        };
        if self.activities.fullscreen.get(&window) == Some(&target) {
            return self.leave_activity_fullscreen(window);
        }
        if window == HostWindow::Main {
            let covered = self.activities.fullscreen.contains_key(&window);
            // The window stays fullscreen from one to the next, and goes back to what it was
            // before the first.
            if self.ui.stage_only {
                self.ui.stage_only = false;
            } else if !covered {
                // What was asked of the window: it may not have got there yet.
                self.ui.was_fullscreen = self.ui.want_fullscreen;
            }
            let mut changed = Changed::STAGE | Changed::TABS;
            self.leave_theatre(&mut changed);
            self.ui.want_fullscreen = true;
            self.chat.mark(changed);
        }
        self.activities.fullscreen.insert(window, target);
        self.chat.mark(Changed::ACTIVITIES);
    }

    pub(super) fn room_asks_fullscreen(&mut self, room: RoomId, on: bool) {
        let target = FullscreenTarget::Activity(room);
        let is_on = self
            .window_of(&target)
            .is_some_and(|window| self.activities.fullscreen.get(&window) == Some(&target));
        if is_on != on {
            self.toggle_fullscreen_of(target);
        }
    }

    /// Whether an activity or a video of the chat fills the main window.
    pub fn activity_covers_window(&self) -> bool {
        self.activities.fullscreen.contains_key(&HostWindow::Main)
    }

    pub(crate) fn leave_activity_fullscreen(&mut self, window: HostWindow) {
        if self.uncover_window(window) && window == HostWindow::Main {
            self.ui.want_fullscreen = self.ui.was_fullscreen;
        }
    }

    /// What filled a window does so no longer, while the window stays as it is.
    pub(crate) fn uncover_window(&mut self, window: HostWindow) -> bool {
        let covered = self.activities.fullscreen.remove(&window).is_some();
        if covered {
            self.chat.mark(Changed::ACTIVITIES);
            if window == HostWindow::Main {
                self.chat.mark(Changed::STAGE | Changed::TABS);
            }
        }
        covered
    }

    // ── Sound ──────────────────────────────────────────────────────────────

    /// The rooms that are heard and not seen: their tabs show a speaker.
    pub(super) fn look_at_speakers(&mut self) {
        let heard = |(room, session): (&RoomId, &RoomSession)| {
            let hidden = !self.is_in_front(room) && self.activities.popout_of(room).is_none();
            (session.audible && hidden).then(|| room.clone())
        };
        let speakers = self.activities.sessions.iter().filter_map(heard).collect();
        if self.activities.speakers != speakers {
            self.activities.speakers = speakers;
            self.chat.mark(Changed::TABS);
        }
    }
}
