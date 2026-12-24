//! Every chat's messages as one value: the core's events and what the interface saw go in, state
//! and the commands to send come out.

use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{
    ChannelId, ChatCommand, ChatEvent, ClientId, Epoch, MessageId, MessageKind, NO_SESSION,
    RequestError,
};

use super::cursor::{Cursors, is_newer_id, waiting_count};
use super::history::{History, Landing, Page, Request};
use super::reactions::{Toggles, apply_reaction, merge_reactors, needs_reactors, recount};
use super::search::Search;
use super::typing::Typing;
use super::unread::{
    BottomPanels, Marker, PanelId, ReadPass, ReadTracker, with_marker_seen, with_panel_at_bottom,
    without_marker,
};
use super::window::{Feed, LoadKind, Window};

/// How long after a page a live reaction may be one the page has counted already.
const PAGE_OVERTAKES_MS: u64 = 10_000;

/// A reaction: the channel, the message and the emoji.
type ReactionKey = (ChannelId, MessageId, String);

/// Something to tell the user once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatNotice {
    /// A refresh of a chat that shows messages failed. One that shows none says so itself.
    LatestLoadFailed {
        channel: ChannelId,
        error: RequestError,
    },
    /// The message jumped to was deleted.
    JumpTargetGone,
    /// The channel of the message jumped to is not one we can open.
    JumpChannelClosed,
    JumpFailed(RequestError),
    /// Our reaction is as it was before.
    ReactionFailed {
        added: bool,
        error: RequestError,
    },
}

impl ChatNotice {
    pub fn text(&self) -> String {
        match self {
            Self::LatestLoadFailed { .. } => "Couldn't load the latest messages.".to_owned(),
            Self::JumpTargetGone => "That message no longer exists.".to_owned(),
            Self::JumpChannelClosed => "That message is in a channel you can't open.".to_owned(),
            Self::JumpFailed(_) => "Couldn't load that message.".to_owned(),
            Self::ReactionFailed { added, error } => {
                let what = if *added { "add" } else { "remove" };
                format!("Failed to {what} reaction: {error}")
            }
        }
    }
}

/// What a change asks of whoever made it.
#[derive(Debug, Clone, Default)]
pub struct ChatOutput {
    /// To send, in order, for the live session.
    pub commands: Vec<ChatCommand>,
    pub notices: Vec<ChatNotice>,
}

/// A chat's divider as it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Divider {
    /// The marker's cursor, which [`ChatMessages::marker_seen`] and an unread jump take.
    pub after: MessageId,
    pub seen: bool,
    /// The unread part may begin above the rows held, so no divider is drawn yet.
    pub starts_above: bool,
    /// The row the divider goes above.
    pub first: Option<MessageId>,
}

/// A chat's search bar as it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchView {
    pub query: String,
    pub matches: Vec<MessageId>,
    /// The match to highlight and scroll to.
    pub current: Option<MessageId>,
    pub counter: Option<String>,
}

/// The messages, read state and typing of every chat.
#[derive(Debug, Clone, Default)]
pub struct ChatMessages {
    epoch: Option<Epoch>,
    highest_epoch: Epoch,
    me: Option<ClientId>,
    /// The session's read cursors are here.
    ready: bool,
    pub(super) feed: Feed,
    cursors: Cursors,
    reads: ReadTracker,
    typing: Typing,
    pub(super) history: BTreeMap<ChannelId, History>,
    pub(super) requests: BTreeMap<u64, Request>,
    pub(super) last_req_id: u64,
    /// The chats on screen.
    pub(super) visible: BTreeSet<ChannelId>,
    /// The chats kept live: their history is loaded.
    pub(super) live: BTreeSet<ChannelId>,
    pub(super) known: BTreeSet<ChannelId>,
    focused: bool,
    pub(super) panels: BottomPanels,
    pub(super) landings: BTreeMap<ChannelId, Landing>,
    pub(super) landing_nonce: u64,
    searches: BTreeMap<ChannelId, Search>,
    reactor_requests: BTreeSet<ReactionKey>,
    /// The chips to be put right by the names asked for.
    recounts: BTreeSet<ReactionKey>,
    /// Our own toggles still out.
    toggles: BTreeMap<ReactionKey, Toggles>,
    /// How far we acknowledged each channel in this session.
    acknowledged: BTreeMap<ChannelId, MessageId>,
    /// The connection is lost.
    offline: bool,
    /// The channels acknowledged while it was.
    unsent_reads: BTreeSet<ChannelId>,
    /// The time as last told.
    pub(super) now_ms: u64,
}

impl ChatMessages {
    pub fn new() -> Self {
        Self::default()
    }

    /// The live session, which the commands given out are for.
    pub fn epoch(&self) -> Option<Epoch> {
        self.epoch
    }

    pub fn me(&self) -> Option<&ClientId> {
        self.me.as_ref()
    }

    pub fn feed(&self) -> &Feed {
        &self.feed
    }

    pub fn window(&self, channel: &ChannelId) -> &Window {
        self.feed.window(channel)
    }

    pub fn cursors(&self) -> &Cursors {
        &self.cursors
    }

    pub fn live_chats(&self) -> &BTreeSet<ChannelId> {
        &self.live
    }

    pub fn marker(&self, channel: &ChannelId) -> Option<&Marker> {
        self.reads.markers().get(channel)
    }

    pub fn divider(&self, channel: &ChannelId) -> Option<Divider> {
        let marker = self.marker(channel)?;
        let window = self.window(channel);
        let starts_above = window.unread_starts_above(Some(&marker.after));
        let first = (!starts_above)
            .then(|| window.first_unread_id(Some(&marker.after), self.me()))
            .flatten()
            .cloned();
        Some(Divider {
            after: marker.after.clone(),
            seen: marker.seen,
            starts_above,
            first,
        })
    }

    /// The known channels that hold something unread.
    pub fn unread_channels(&self) -> BTreeSet<ChannelId> {
        self.known
            .iter()
            .filter(|c| self.cursors.is_unread(c))
            .cloned()
            .collect()
    }

    /// The conversations waiting for us among the known channels.
    pub fn waiting_count(&self, is_dm: impl Fn(&ChannelId) -> bool) -> usize {
        waiting_count(self.known.iter().map(|c| (c, is_dm(c))), &self.cursors)
    }

    /// Who else is typing in a channel, longest since their last notice first.
    pub fn typing_in(&self, channel: &ChannelId) -> Vec<ClientId> {
        self.typing.typing_in(channel, self.me())
    }

    /// When [`ChatMessages::expire_typing`] next has something to do.
    pub fn next_typing_expiry(&self) -> Option<u64> {
        self.typing.next_expiry()
    }

    pub fn landing(&self, channel: &ChannelId) -> Option<&Landing> {
        self.landings.get(channel)
    }

    pub fn search(&self, channel: &ChannelId) -> Option<SearchView> {
        let search = self.searches.get(channel)?;
        let matches = search.matches(self.window(channel).rows());
        Some(SearchView {
            query: search.query().to_owned(),
            current: search.current(&matches).cloned(),
            counter: search.counter(&matches),
            matches,
        })
    }

    /// The chats on screen and the voice channel we are in. Those on screen are kept live, or else
    /// the joined channel's, so it stays loaded while other things are shown. A chat that becomes
    /// live loads its newest page; rows that stop short of the present are not shown again.
    pub fn set_chats(
        &mut self,
        visible: BTreeSet<ChannelId>,
        voice: Option<&ChannelId>,
    ) -> ChatOutput {
        let mut out = ChatOutput::default();
        let live = match voice {
            Some(voice) if visible.is_empty() => BTreeSet::from([voice.clone()]),
            _ => visible.clone(),
        };
        let was_visible = std::mem::replace(&mut self.visible, visible);
        let was_live = std::mem::replace(&mut self.live, live);
        if self.epoch.is_none() {
            return out;
        }
        for channel in was_visible.difference(&self.visible.clone()) {
            self.leave_screen(channel, &mut out);
        }
        for channel in self.live.clone() {
            let entered_live = !was_live.contains(&channel);
            let entered_screen = self.visible.contains(&channel) && !was_visible.contains(&channel);
            if !entered_live && !entered_screen {
                continue;
            }
            // A jump on its way brings its own window.
            if self.history_of(&channel).loading == Some(LoadKind::Jump) {
                continue;
            }
            let detached = !self.window(&channel).at_latest();
            if !entered_live && !detached {
                continue;
            }
            if detached {
                self.drop_window(&channel);
            }
            self.landings.remove(&channel);
            self.load_latest(&channel, &mut out);
        }
        self.read_pass(&mut out);
        let visible = &self.visible;
        self.panels.retain(|_, c| visible.contains(c));
        out
    }

    fn leave_screen(&mut self, channel: &ChannelId, out: &mut ChatOutput) {
        // A jump that had dropped a newest page leaves a live chat to load it again.
        let history = self.history_of(channel);
        let jumping = history.loading == Some(LoadKind::Jump);
        let hole = jumping && history.hole_after.is_some();
        let reload = hole || (jumping && history.reload_after_jump);
        if jumping {
            self.cancel_jump(channel);
        }
        self.landings.remove(channel);
        self.searches.remove(channel);
        let live = self.live.contains(channel);
        // Rows with a hole that nothing is closing are dropped like rows off the present.
        let detached = !self.window(channel).at_latest() || (hole && !live);
        if detached {
            self.drop_window(channel);
        }
        if (detached || reload) && live {
            self.load_latest(channel, out);
        }
    }

    /// The channels that exist. Only these are read and acknowledged. What is held of a channel not
    /// named here is kept: the list and the events come in no order.
    pub fn set_known_channels(&mut self, known: BTreeSet<ChannelId>) -> ChatOutput {
        let mut out = ChatOutput::default();
        self.known = known;
        self.read_pass(&mut out);
        out
    }

    /// A channel that existed is gone: everything held of it goes.
    pub fn remove_channel(&mut self, channel: &ChannelId) -> ChatOutput {
        let mut out = ChatOutput::default();
        self.supersede(channel);
        self.feed.forget(channel);
        self.cursors.forget(channel);
        self.reads.forget(channel);
        self.typing.forget(channel);
        self.history.remove(channel);
        self.forget_bottom(channel);
        self.landings.remove(channel);
        self.searches.remove(channel);
        self.reactor_requests.retain(|(c, ..)| c != channel);
        self.recounts.retain(|(c, ..)| c != channel);
        self.toggles.retain(|(c, ..), _| c != channel);
        self.acknowledged.remove(channel);
        self.unsent_reads.remove(channel);
        self.known.remove(channel);
        self.read_pass(&mut out);
        out
    }

    pub fn set_focused(&mut self, focused: bool) -> ChatOutput {
        let mut out = ChatOutput::default();
        self.focused = focused;
        self.read_pass(&mut out);
        out
    }

    /// Whether the connection is there. Once it is back, what was read meanwhile is acknowledged
    /// again: nothing says whether it got through.
    pub fn set_online(&mut self, online: bool) -> ChatOutput {
        let mut out = ChatOutput::default();
        self.offline = !online;
        if online {
            for channel in std::mem::take(&mut self.unsent_reads) {
                let last = self.cursors.read_state(&channel).cloned();
                self.acknowledge(channel, last, &mut out);
            }
        }
        out
    }

    fn acknowledge(&mut self, channel: ChannelId, last: Option<MessageId>, out: &mut ChatOutput) {
        match &last {
            Some(last) => drop(self.acknowledged.insert(channel.clone(), last.clone())),
            None => drop(self.acknowledged.remove(&channel)),
        }
        if self.offline {
            self.unsent_reads.insert(channel.clone());
        }
        out.commands.push(ChatCommand::AckRead {
            channel,
            last_message_id: last,
        });
    }

    /// The server's snapshot came. Where it does not know of an acknowledgement of ours, that one
    /// was lost: the channel is read as far as before, and the server is told again.
    fn read_as_before(&mut self, out: &mut ChatOutput) {
        self.unsent_reads.clear();
        for (channel, read) in self.acknowledged.clone() {
            let Some(last) = self.cursors.last_message(&channel) else {
                continue;
            };
            let to = if is_newer_id(&read, last) {
                last.clone()
            } else {
                read
            };
            let known = self.cursors.read_state(&channel);
            if known.is_none_or(|known| is_newer_id(&to, known)) {
                self.cursors.read(channel.clone(), Some(to.clone()));
                self.acknowledge(channel, Some(to), out);
            }
        }
    }

    /// Whether a panel's list of a chat is at its bottom. Report it on every layout: a report is
    /// forgotten when the rows under it are replaced, and a repeated one costs nothing. It counts
    /// only while the window reaches the present.
    pub fn set_at_bottom(
        &mut self,
        panel: PanelId,
        channel: &ChannelId,
        at_bottom: bool,
    ) -> ChatOutput {
        let mut out = ChatOutput::default();
        if let Some(panels) = with_panel_at_bottom(&self.panels, panel, channel, at_bottom) {
            self.panels = panels;
            self.read_pass(&mut out);
        }
        out
    }

    /// The divider of the marker after `after` has been in view.
    pub fn marker_seen(&mut self, channel: &ChannelId, after: &MessageId) -> ChatOutput {
        let mut out = ChatOutput::default();
        if let Some(markers) = with_marker_seen(&self.reads.markers, channel, after) {
            self.reads.markers = markers;
            self.read_pass(&mut out);
        }
        out
    }

    /// "Mark as read": it acknowledges at once, wherever the list is scrolled.
    pub fn mark_read(&mut self, channel: &ChannelId) -> ChatOutput {
        let mut out = ChatOutput::default();
        self.put_marker_away(channel);
        if self.epoch.is_some() && self.ready {
            let latest = self.cursors.last_message(channel).cloned();
            if latest.as_ref() != self.cursors.read_state(channel) {
                self.cursors.read(channel.clone(), latest.clone());
                self.acknowledge(channel.clone(), latest, &mut out);
            }
        }
        self.read_pass(&mut out);
        out
    }

    fn put_marker_away(&mut self, channel: &ChannelId) {
        if let Some(markers) = without_marker(&self.reads.markers, channel) {
            self.reads.markers = markers;
        }
    }

    /// We are about to send a message to a chat: the conversation is caught up on, and the chat
    /// goes back to the present so the message lands in view. Call it before the send, so that the
    /// message counts as arriving during that load.
    pub fn prepare_send(&mut self, channel: &ChannelId) -> ChatOutput {
        let mut out = ChatOutput::default();
        if self.epoch.is_none() {
            return out;
        }
        self.put_marker_away(channel);
        // A jump still on its way must not pull the view away after sending.
        if !self.window(channel).at_latest() {
            self.return_to_present(channel, &mut out);
        } else if self.history_of(channel).loading == Some(LoadKind::Jump) {
            let history = self.history_of(channel);
            if history.reload_after_jump || history.hole_after.is_some() {
                self.load_latest(channel, &mut out);
            } else {
                self.cancel_jump(channel);
            }
        }
        self.read_pass(&mut out);
        out
    }

    /// The view scrolled to a landing.
    pub fn landed(&mut self, channel: &ChannelId, nonce: u64) {
        if self.landings.get(channel).is_some_and(|l| l.nonce == nonce) {
            self.landings.remove(channel);
        }
    }

    /// We toggled a reaction: shown at once, and put back to what the server has when it fails.
    pub fn toggle_reaction(
        &mut self,
        channel: &ChannelId,
        message: &MessageId,
        emoji: &str,
    ) -> ChatOutput {
        let mut out = ChatOutput::default();
        if self.epoch.is_none() {
            return out;
        }
        let (Some(me), Some(row)) = (&self.me, self.feed.window(channel).message(message)) else {
            return out;
        };
        let me = me.clone();
        let had = row.reactions.iter().any(|r| r.emoji == emoji && r.me);
        let add = !had;
        self.toggles
            .entry((channel.clone(), message.clone(), emoji.to_owned()))
            .or_insert_with(|| Toggles::new(had))
            .asked(add);
        self.react(channel, message, emoji, &me, add);
        out.commands.push(ChatCommand::ToggleReaction {
            channel: channel.clone(),
            message: message.clone(),
            emoji: emoji.to_owned(),
            add,
        });
        out
    }

    fn react(
        &mut self,
        channel: &ChannelId,
        message: &MessageId,
        emoji: &str,
        client: &ClientId,
        added: bool,
    ) {
        let me = self.me.clone();
        self.feed.edit_message(channel, message, |m| {
            apply_reaction(&mut m.reactions, emoji, client, added, me.as_ref())
        });
        // Of a row that missed changes only the chip is news to the page on its way.
        if self.page_out(channel)
            && let Some(history) = self.history.get_mut(channel)
            && history.outdated
            && !history.updated.contains_key(message)
        {
            history.reacted.insert((message.clone(), emoji.to_owned()));
            return;
        }
        self.note_changed(channel, message, |copy| {
            copy.map(|mut m| {
                apply_reaction(&mut m.reactions, emoji, client, added, me.as_ref());
                m
            })
        });
    }

    /// Our own reaction is or is not there, as far as `toggled` knows of it.
    fn own_reaction(
        &mut self,
        key: ReactionKey,
        otherwise: bool,
        toggled: impl FnOnce(&mut Toggles) -> Option<bool>,
    ) {
        let there = match self.toggles.get_mut(&key) {
            Some(toggles) => toggled(toggles),
            None => Some(otherwise),
        };
        // Another toggle is still out, and shows.
        let Some(there) = there else { return };
        self.toggles.remove(&key);
        if let Some(me) = self.me.clone() {
            let (channel, message, emoji) = key;
            self.react(&channel, &message, &emoji, &me, there);
        }
    }

    /// Whether a live reaction of somebody else may be counted already: a page came just now, which
    /// may have been read after it, and the chip does not say who is behind it.
    fn may_be_counted(
        &self,
        channel: &ChannelId,
        message: &MessageId,
        emoji: &str,
        client: &ClientId,
    ) -> bool {
        let page_at = self.history.get(channel).and_then(|h| h.page_at_ms);
        page_at.is_some_and(|at| self.now_ms.saturating_sub(at) < PAGE_OVERTAKES_MS)
            && self.me() != Some(client)
            && self
                .window(channel)
                .message(message)
                .and_then(|m| m.reactions.iter().find(|r| r.emoji == emoji))
                .is_some_and(|chip| !chip.reactors_loaded && !chip.reactors.contains(client))
    }

    /// Asks who is behind a chip whose count may be wrong, to put it right.
    pub(super) fn ask_recount(
        &mut self,
        channel: &ChannelId,
        message: &MessageId,
        emoji: &str,
        out: &mut ChatOutput,
    ) {
        let Some(row) = self.feed.window(channel).message(message) else {
            return;
        };
        let chip = row.reactions.iter().find(|r| r.emoji == emoji);
        let expected_count = chip.map_or(0, |chip| chip.count);
        let key = (channel.clone(), message.clone(), emoji.to_owned());
        self.recounts.insert(key.clone());
        if self.reactor_requests.insert(key) {
            out.commands.push(ChatCommand::FetchReactors {
                channel: channel.clone(),
                message: message.clone(),
                emoji: emoji.to_owned(),
                expected_count,
            });
        }
    }

    /// A chip is hovered: asks who reacted, once.
    pub fn load_reactors(
        &mut self,
        channel: &ChannelId,
        message: &MessageId,
        emoji: &str,
    ) -> ChatOutput {
        let mut out = ChatOutput::default();
        if self.epoch.is_none() {
            return out;
        }
        let chip = self
            .feed
            .window(channel)
            .message(message)
            .and_then(|m| m.reactions.iter().find(|r| r.emoji == emoji));
        let Some(chip) = chip.filter(|chip| needs_reactors(chip, self.me.as_ref())) else {
            return out;
        };
        let expected_count = chip.count;
        let key = (channel.clone(), message.clone(), emoji.to_owned());
        if self.reactor_requests.insert(key) {
            out.commands.push(ChatCommand::FetchReactors {
                channel: channel.clone(),
                message: message.clone(),
                emoji: emoji.to_owned(),
                expected_count,
            });
        }
        out
    }

    /// We typed in a chat's composer.
    pub fn typed(&mut self, channel: &ChannelId, now_ms: u64) -> ChatOutput {
        let mut out = ChatOutput::default();
        if self.epoch.is_some() && self.typing.notice(channel, now_ms) {
            out.commands.push(ChatCommand::SendTyping {
                channel: channel.clone(),
            });
        }
        out
    }

    /// Drops the typing notices that have run out. `true`: some did.
    pub fn expire_typing(&mut self, now_ms: u64) -> bool {
        self.now_ms = now_ms;
        self.typing.expire(now_ms)
    }

    /// A DM's ring ran out, or its call ended without us: the newest call there reads as missed.
    pub fn mark_missed_call(&mut self, channel: &ChannelId) {
        self.feed.mark_missed_call(channel);
    }

    /// Opens a chat's search bar, keeping the query of one already open.
    pub fn open_search(&mut self, channel: &ChannelId) {
        self.searches.entry(channel.clone()).or_default();
    }

    pub fn set_search_query(&mut self, channel: &ChannelId, query: impl Into<String>) {
        if let Some(search) = self.searches.get_mut(channel) {
            search.set_query(query);
            search.settle(&search.matches(self.feed.window(channel).rows()));
        }
    }

    /// The next match (`1`) or the one before (`-1`).
    pub fn step_search(&mut self, channel: &ChannelId, delta: isize) {
        if let Some(search) = self.searches.get_mut(channel) {
            let matches = search.matches(self.feed.window(channel).rows());
            search.step(delta, &matches);
        }
    }

    pub fn close_search(&mut self, channel: &ChannelId) {
        self.searches.remove(channel);
    }

    /// An event of the core. One of another session than the live one changes nothing; events this
    /// part of the model has no use for change nothing either.
    pub fn handle(&mut self, epoch: Epoch, event: ChatEvent) -> ChatOutput {
        let out = self.take_event(epoch, event);
        // A match that has gone leaves its place to another now, not when the search is next
        // looked at: it may match again by then.
        for (channel, search) in &mut self.searches {
            search.settle(&search.matches(self.feed.window(channel).rows()));
        }
        out
    }

    fn take_event(&mut self, epoch: Epoch, event: ChatEvent) -> ChatOutput {
        let mut out = ChatOutput::default();
        match event {
            ChatEvent::SessionOpened { me } => {
                // A late event of a session that is over must not bring it back.
                if epoch != NO_SESSION && epoch > self.highest_epoch {
                    self.end_session();
                    self.epoch = Some(epoch);
                    self.highest_epoch = epoch;
                    self.me = Some(me);
                    for channel in self.live.clone() {
                        self.load_latest(&channel, &mut out);
                    }
                }
                return out;
            }
            _ if self.epoch != Some(epoch) => return out,
            ChatEvent::SessionClosed => {
                self.end_session();
                return out;
            }
            ChatEvent::ReadyChat {
                was_resync,
                read_states,
                channel_last_message,
                ..
            } => {
                self.cursors.ready(read_states, channel_last_message);
                self.ready = true;
                self.read_as_before(&mut out);
                if was_resync {
                    self.resync(&mut out);
                }
            }
            ChatEvent::ChannelUpdated {
                channel,
                last_message_id,
                ..
            } => self.cursors.channel_updated(channel, last_message_id),
            ChatEvent::ReadStateUpdated {
                channel,
                last_acknowledged_message_id,
            } => self.cursors.read(channel, last_acknowledged_message_id),
            ChatEvent::LatestPage {
                req_id,
                channel,
                result,
            } => self.page(req_id, channel, Page::Latest(result), &mut out),
            ChatEvent::OlderPage {
                req_id,
                channel,
                before,
                result,
            } => self.page(req_id, channel, Page::Older(before, result), &mut out),
            ChatEvent::NewerPage {
                req_id,
                channel,
                after,
                result,
            } => self.page(req_id, channel, Page::Newer(after, result), &mut out),
            ChatEvent::AroundPage {
                req_id,
                channel,
                around,
                result,
            } => self.page(req_id, channel, Page::Around(around, result), &mut out),
            ChatEvent::MessageCreated(message) => {
                let channel = message.channel_id.clone();
                let id = message.id.clone();
                // What the server writes about calls and activities does not mean that whoever
                // caused it is done typing.
                if !matches!(
                    message.kind,
                    MessageKind::CallStarted | MessageKind::CallEnded | MessageKind::Activity
                ) {
                    self.typing.stopped(&message.author_id);
                }
                let mentions_me = self
                    .me()
                    .is_some_and(|me| message.mention_everyone || message.mentions.contains(me));
                if mentions_me && self.me() != Some(&message.author_id) {
                    self.cursors.mentioned(channel.clone(), &id);
                }
                // What we wrote ourselves is no news to us, wherever we wrote it.
                let read_with_it = self.ready
                    && self.me() == Some(&message.author_id)
                    && !self.cursors.is_unread(&channel);
                self.history_of(&channel).arrivals += 1;
                self.feed.append_live(&channel, message);
                self.cursors.created(channel.clone(), &id);
                if read_with_it && self.cursors.is_unread(&channel) {
                    self.cursors.read(channel.clone(), Some(id.clone()));
                    self.acknowledge(channel, Some(id), &mut out);
                }
            }
            ChatEvent::MessageUpdated { channel, message } => {
                let id = message.id.clone();
                self.feed.update_message(&channel, message.clone());
                self.note_changed(&channel, &id, |_| Some(message));
                return out;
            }
            ChatEvent::MessageDeleted {
                channel,
                message_id,
                last_message_id,
            } => {
                self.note_deleted(&channel, &message_id);
                self.feed.remove_message(&channel, &message_id);
                self.reactor_requests.retain(|(_, m, _)| m != &message_id);
                self.recounts.retain(|(_, m, _)| m != &message_id);
                self.toggles.retain(|(_, m, _), _| m != &message_id);
                self.cursors.deleted(channel, &message_id, last_message_id);
            }
            ChatEvent::ReactionChanged {
                channel,
                message_id,
                emoji,
                client,
                added,
            } => {
                if self.me() == Some(&client) {
                    let key = (channel, message_id, emoji);
                    self.own_reaction(key, added, |toggles| toggles.told(added));
                    return out;
                }
                let unsure = self.may_be_counted(&channel, &message_id, &emoji, &client);
                self.react(&channel, &message_id, &emoji, &client, added);
                if unsure {
                    self.ask_recount(&channel, &message_id, &emoji, &mut out);
                }
                return out;
            }
            ChatEvent::ReactionFailed {
                channel,
                message_id,
                emoji,
                added,
                error,
            } => {
                let key = (channel, message_id, emoji);
                self.own_reaction(key, !added, |toggles| toggles.failed(added));
                out.notices
                    .push(ChatNotice::ReactionFailed { added, error });
                return out;
            }
            ChatEvent::ReactorsLoaded {
                channel,
                message_id,
                emoji,
                expected_count,
                result,
            } => {
                let key = (channel.clone(), message_id.clone(), emoji.clone());
                self.reactor_requests.remove(&key);
                if self.recounts.remove(&key) {
                    let shown = self.window(&channel).message(&message_id).map(|m| {
                        let chip = m.reactions.iter().find(|r| r.emoji == emoji);
                        chip.map_or(0, |chip| chip.count)
                    });
                    if result.is_ok() && shown.is_some_and(|count| count != expected_count) {
                        self.ask_recount(&channel, &message_id, &emoji, &mut out);
                        return out;
                    }
                    if let Ok(reactors) = &result
                        && !self.toggles.contains_key(&key)
                    {
                        let me = self.me.clone();
                        self.feed.edit_message(&channel, &message_id, |m| {
                            let all = &mut m.reactions;
                            recount(all, &emoji, expected_count, reactors, me.as_ref())
                        });
                    }
                }
                // A failed fetch asks again on the next hover. One whose count has moved may name
                // somebody who took the reaction back.
                if let Ok(reactors) = result {
                    self.feed.edit_message(&channel, &message_id, |m| {
                        let chip = m
                            .reactions
                            .iter_mut()
                            .find(|r| r.emoji == emoji && r.count == expected_count);
                        chip.map(|chip| merge_reactors(chip, &reactors)).is_some()
                    });
                }
                return out;
            }
            ChatEvent::TypingStarted {
                channel,
                client,
                at_unix_ms,
            } => {
                self.typing.started(channel, client, at_unix_ms);
                return out;
            }
            _ => return out,
        }
        self.read_pass(&mut out);
        out
    }

    /// Messages, edits and deletes may have been missed. A live chat at the present loads its
    /// newest page again; one standing in older history keeps its rows and its place, and is noted
    /// as having missed messages. What is held of the other chats is dropped.
    fn resync(&mut self, out: &mut ChatOutput) {
        self.reads.read_again();
        let held: Vec<ChannelId> = self.feed.windows.keys().cloned().collect();
        for channel in held {
            if !self.live.contains(&channel) {
                self.drop_window(&channel);
            }
        }
        for channel in self.live.clone() {
            // Whatever is out for the chat may have been read before the messages that were
            // missed, so it is caught up on as if they had arrived meanwhile.
            let history = self.history_of(&channel);
            history.arrivals += 1;
            history.outdated = true;
            let window = self.feed.window(&channel);
            // Rows a failure took off the present are still what the person takes for it.
            if !window.at_latest && !window.held_back {
                self.feed.note_missed(&channel);
                continue;
            }
            if window.at_latest {
                let newest = window.newest_id().cloned();
                self.history_of(&channel)
                    .may_miss_after(newest.unwrap_or_else(|| MessageId::from(0)));
            }
            self.landings.remove(&channel);
            self.load_latest(&channel, out);
        }
    }

    /// Drops everything that belongs to a session. What the interface said stays.
    fn end_session(&mut self) {
        self.epoch = None;
        self.me = None;
        self.ready = false;
        self.feed.clear();
        self.cursors = Cursors::default();
        self.reads.clear();
        self.typing.clear();
        self.history.clear();
        self.requests.clear();
        self.panels.clear();
        self.landings.clear();
        self.searches.clear();
        self.reactor_requests.clear();
        self.recounts.clear();
        self.toggles.clear();
        self.acknowledged.clear();
        self.unsent_reads.clear();
    }

    /// Run after everything that could change what is read.
    pub(super) fn read_pass(&mut self, out: &mut ChatOutput) {
        // Before the cursors are here there is nothing to mark and nothing to acknowledge; a pass
        // then would count the chats as read without their dividers.
        if self.epoch.is_none() || !self.ready {
            return;
        }
        let at_bottom: BTreeSet<ChannelId> = self
            .panels
            .values()
            .filter(|c| self.feed.window(c).settled_at_latest())
            .cloned()
            .collect();
        let acks = self.reads.run(
            &ReadPass {
                visible: &self.visible,
                focused: self.focused,
                known: &self.known,
                at_bottom: &at_bottom,
                online: true,
            },
            &mut self.cursors,
        );
        for (channel, last) in acks {
            self.acknowledge(channel, last, out);
        }
    }
}
