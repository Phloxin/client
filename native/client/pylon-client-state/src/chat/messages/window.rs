//! The part of each channel's history that is held. A channel's rows are always one run of its
//! history, oldest first. Beside them: whether they reach the channel's first message and its
//! newest, what is loading and what failed.

use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{ChannelId, ClientId, Message, MessageId, MessageKind, ReplyPreview};

use super::cursor::{age, is_newer_id};
use super::reactions::keep_reactors;

/// The server's largest page; a shorter page means that end was reached.
pub const PAGE_SIZE: usize = 50;
/// Live messages trim a channel back to this many rows. Paging never trims.
pub const MAX_CHANNEL_ROWS: usize = 500;

/// Whether a page is as long as the server sends, so that more may follow it.
pub fn is_full_page(page: &[Message]) -> bool {
    page.len() >= PAGE_SIZE
}

/// What a channel is loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadKind {
    /// The newest page.
    Latest,
    /// The page before the oldest row.
    Older,
    /// The page after the newest row.
    Newer,
    /// The page around a message.
    Jump,
}

/// A load that failed and waits for a retry instead of being asked for again by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// The newest page.
    Latest,
    /// Paging backwards.
    Older,
    /// Paging forwards.
    Newer,
}

/// One channel's rows and what is known about them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub(super) rows: Vec<Message>,
    pub(super) at_start: bool,
    pub(super) at_latest: bool,
    pub(super) loading: Option<LoadKind>,
    pub(super) error: Option<Edge>,
    pub(super) missed_live: bool,
    pub(super) swaps: u64,
    pub(super) revision: u64,
    /// Whether a load, a jump or a trim ever said something about this window. Live messages alone
    /// do not.
    pub(super) touched: bool,
    /// Off the present only because a load that was to keep the rows whole failed: the page that
    /// brings them back comes from where the list already is.
    pub(super) held_back: bool,
}

/// What a channel without a window has: attached to the present, its start unknown.
static DEFAULT_WINDOW: Window = Window::new();

impl Default for Window {
    fn default() -> Self {
        Self::new()
    }
}

impl Window {
    pub const fn new() -> Self {
        Self {
            rows: Vec::new(),
            at_start: false,
            at_latest: true,
            loading: None,
            error: None,
            missed_live: false,
            swaps: 0,
            revision: 0,
            touched: false,
            held_back: false,
        }
    }

    /// The messages held, oldest first.
    pub fn rows(&self) -> &[Message] {
        &self.rows
    }

    /// The channel's first message is held, or it has none.
    pub fn at_start(&self) -> bool {
        self.at_start
    }

    /// The rows reach the present, so live messages join them.
    pub fn at_latest(&self) -> bool {
        self.at_latest
    }

    pub fn loading(&self) -> Option<LoadKind> {
        self.loading
    }

    pub fn error(&self) -> Option<Edge> {
        self.error
    }

    /// A live message was left out because the rows stop short of the present.
    pub fn missed_live(&self) -> bool {
        self.missed_live
    }

    /// Counts the times the rows were replaced by others from elsewhere in the history, after
    /// which a scroll position kept from before means nothing.
    pub fn swaps(&self) -> u64 {
        self.swaps
    }

    /// Counts the changes to the rows and to everything beside them. Equal numbers: nothing
    /// changed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn message(&self, id: &MessageId) -> Option<&Message> {
        self.position(id).map(|at| &self.rows[at])
    }

    pub fn oldest_id(&self) -> Option<&MessageId> {
        self.rows.first().map(|m| &m.id)
    }

    pub fn newest_id(&self) -> Option<&MessageId> {
        self.rows.last().map(|m| &m.id)
    }

    /// The window holds the channel's newest messages and no load is about to replace them, so a
    /// list at its bottom is at the bottom of the channel.
    pub fn settled_at_latest(&self) -> bool {
        self.touched
            && self.at_latest
            && !matches!(self.loading, Some(LoadKind::Latest | LoadKind::Jump))
            && self.error != Some(Edge::Latest)
    }

    /// Whether a list near its top should ask for the page before.
    pub fn wants_older(&self) -> bool {
        !self.rows.is_empty()
            && self.loading.is_none()
            && !self.at_start
            && self.error != Some(Edge::Older)
    }

    /// Whether a list near its bottom should ask for the page after.
    pub fn wants_newer(&self) -> bool {
        !self.rows.is_empty()
            && self.loading.is_none()
            && !self.at_latest
            && self.error != Some(Edge::Newer)
    }

    /// Where the unread part starts among the rows: the oldest message newer than the read cursor
    /// `after` that somebody else wrote. Our own messages are never news to us.
    pub fn first_unread_id(
        &self,
        after: Option<&MessageId>,
        me: Option<&ClientId>,
    ) -> Option<&MessageId> {
        let after = after?;
        self.rows
            .iter()
            .find(|m| is_newer_id(&m.id, after) && me != Some(&m.author_id))
            .map(|m| &m.id)
    }

    /// Whether the unread part may start above the rows: the oldest of them is already past the
    /// read cursor and the channel's start is not held.
    pub fn unread_starts_above(&self, after: Option<&MessageId>) -> bool {
        match (after, self.oldest_id()) {
            (Some(after), Some(oldest)) => !self.at_start && is_newer_id(oldest, after),
            _ => false,
        }
    }

    fn position(&self, id: &MessageId) -> Option<usize> {
        let at = self.rows.partition_point(|m| age(&m.id) < age(id));
        self.rows.get(at).is_some_and(|m| &m.id == id).then_some(at)
    }

    fn changed(&mut self) {
        self.revision += 1;
    }

    /// The window's own state was set, not only its rows.
    fn patched(&mut self) {
        self.touched = true;
        self.changed();
    }

    /// Replaces the rows, keeping what only this client knows about a message.
    fn replace_rows(&mut self, mut rows: Vec<Message>) {
        let missed: BTreeSet<&MessageId> = self
            .rows
            .iter()
            .filter(|m| m.missed_call)
            .map(|m| &m.id)
            .collect();
        for row in &mut rows {
            row.missed_call |= missed.contains(&row.id);
        }
        self.rows = rows;
    }
}

/// A page as rows: one per id, oldest first.
fn page_rows(mut page: Vec<Message>) -> Vec<Message> {
    page.sort_by_key(|m| age(&m.id));
    // Of two copies of a message the later one stays.
    page.reverse();
    page.dedup_by(|a, b| a.id == b.id);
    page.reverse();
    page
}

/// The message this one answers is gone, and what the reply showed of it with it. `true`: it was
/// not known yet.
pub(super) fn original_deleted(reply: &mut ReplyPreview) -> bool {
    let gone = ReplyPreview {
        message_id: reply.message_id.clone(),
        author_id: None,
        kind: MessageKind::Default,
        content: String::new(),
        attachment_count: 0,
        has_embeds: false,
        call_duration_ms: None,
        label: None,
        deleted: true,
    };
    let changed = *reply != gone;
    *reply = gone;
    changed
}

/// How [`Feed::apply_around_page`] treats a page that does not hold its target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AroundOptions {
    /// Landing near the target is enough: a read cursor may name a deleted message.
    pub any_target: bool,
    /// A live message came in while the page was out. It joined the rows being replaced, so a
    /// window that stops short of the present missed it.
    pub arrived_live: bool,
}

/// Every channel's window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    pub(super) windows: BTreeMap<ChannelId, Window>,
}

impl Feed {
    /// A channel's window; an empty one attached to the present when nothing is held.
    pub fn window(&self, channel: &ChannelId) -> &Window {
        self.windows.get(channel).unwrap_or(&DEFAULT_WINDOW)
    }

    fn entry(&mut self, channel: &ChannelId) -> &mut Window {
        self.windows.entry(channel.clone()).or_default()
    }

    /// A request starts. The newest page clears any error, a page request only its own edge's; a
    /// jump leaves the window, errors included, as it is until it lands.
    pub fn start_load(&mut self, channel: &ChannelId, kind: LoadKind) {
        let window = self.entry(channel);
        let keep = match kind {
            LoadKind::Latest => false,
            LoadKind::Older => window.error != Some(Edge::Older),
            LoadKind::Newer => window.error != Some(Edge::Newer),
            LoadKind::Jump => true,
        };
        window.loading = Some(kind);
        if !keep {
            window.error = None;
        }
        window.patched();
    }

    /// A request failed. `edge` is remembered; `None` only ends the load.
    pub fn fail_load(&mut self, channel: &ChannelId, edge: Option<Edge>) {
        let window = self.entry(channel);
        window.loading = None;
        window.error = edge.or(window.error);
        window.patched();
    }

    /// The newest page. It replaces the channel's rows, except rows that arrived live while it was
    /// out: newer than the page's newest, and newer than `held_newest`, the newest row held when
    /// the request started. A row held before then and missing from the page was deleted
    /// meanwhile.
    pub fn apply_latest_page(
        &mut self,
        channel: &ChannelId,
        page: Vec<Message>,
        at_start: bool,
        held_newest: Option<&MessageId>,
    ) {
        let window = self.entry(channel);
        let mut rows = page_rows(page);
        let newest = rows.last().map(|m| m.id.clone());
        let in_page: BTreeSet<&MessageId> = rows.iter().map(|m| &m.id).collect();
        let arrived = |id: &MessageId| {
            newest.as_ref().is_none_or(|n| is_newer_id(id, n))
                && held_newest.is_none_or(|h| is_newer_id(id, h))
        };
        let kept: Vec<Message> = window
            .rows
            .iter()
            .filter(|m| !in_page.contains(&m.id) && arrived(&m.id))
            .cloned()
            .collect();
        rows.extend(kept);
        rows.sort_by_key(|m| age(&m.id));
        window.replace_rows(rows);
        // Coming back to the present from elsewhere in the history swaps the view.
        if !window.at_latest && !window.held_back {
            window.swaps += 1;
        }
        window.held_back = false;
        window.at_start = at_start;
        window.at_latest = true;
        window.loading = None;
        window.error = None;
        window.missed_live = false;
        window.patched();
    }

    /// The page around `target`. It replaces the channel's rows: the window now stops wherever the
    /// page does. `false`, with nothing changed, when the target is missing from the page and
    /// landing near it is not enough.
    pub fn apply_around_page(
        &mut self,
        channel: &ChannelId,
        page: Vec<Message>,
        target: &MessageId,
        at_start: bool,
        at_latest: bool,
        options: AroundOptions,
    ) -> bool {
        let rows = page_rows(page);
        if !options.any_target && !rows.iter().any(|m| &m.id == target) {
            return false;
        }
        let window = self.entry(channel);
        window.replace_rows(rows);
        window.at_start = at_start;
        window.at_latest = at_latest;
        window.loading = None;
        window.error = None;
        window.missed_live = !at_latest && options.arrived_live;
        window.held_back = false;
        window.swaps += 1;
        window.patched();
        true
    }

    /// Drops a channel's rows and starts its window over: what it held is not to be shown again.
    pub fn drop_window(&mut self, channel: &ChannelId) {
        if let Some(window) = self.windows.get_mut(channel) {
            *window = Window {
                swaps: window.swaps + 1,
                revision: window.revision + 1,
                ..Window::new()
            };
        }
    }

    /// A page of messages before `before`. It is added only while `before` is still the channel's
    /// oldest row; otherwise the window moved meanwhile and the page would not join it. Returns how
    /// many rows were added.
    pub fn apply_older_page(
        &mut self,
        channel: &ChannelId,
        page: Vec<Message>,
        before: &MessageId,
        at_start: bool,
    ) -> usize {
        let window = self.entry(channel);
        if window.loading == Some(LoadKind::Older) {
            window.loading = None;
        }
        if window.oldest_id() != Some(before) {
            window.patched();
            return 0;
        }
        // Everything older than the oldest row is new to the window.
        let mut rows = page_rows(page);
        rows.retain(|m| is_newer_id(before, &m.id));
        let added = rows.len();
        if added > 0 {
            rows.append(&mut window.rows);
            window.rows = rows;
        }
        window.at_start = at_start;
        window.patched();
        added
    }

    /// A page of messages after `after`, merged with what the window holds: live messages may
    /// already have added some of them. Returns how many rows were added.
    pub fn apply_newer_page(
        &mut self,
        channel: &ChannelId,
        page: Vec<Message>,
        after: &MessageId,
        at_latest: bool,
    ) -> usize {
        let window = self.entry(channel);
        if window.loading == Some(LoadKind::Newer) {
            window.loading = None;
        }
        let mut fresh = page_rows(page);
        fresh.retain(|m| is_newer_id(&m.id, after) && window.position(&m.id).is_none());
        let added = fresh.len();
        if added > 0 {
            window.rows.append(&mut fresh);
            window.rows.sort_by_key(|m| age(&m.id));
        }
        window.at_latest = at_latest;
        if at_latest {
            window.missed_live = false;
            window.held_back = false;
        }
        window.patched();
        added
    }

    /// A live message. A window that stops short of the present takes none (it would leave a gap);
    /// it only notes that it missed one. Past [`MAX_CHANNEL_ROWS`] the oldest rows go, and with
    /// them the start of the channel.
    pub fn append_live(&mut self, channel: &ChannelId, message: Message) {
        let window = self.entry(channel);
        if !window.at_latest {
            if !window.missed_live {
                window.missed_live = true;
                window.patched();
            }
            return;
        }
        if window.position(&message.id).is_some() {
            return;
        }
        // Sends can arrive out of order.
        let at = window
            .rows
            .partition_point(|m| age(&m.id) < age(&message.id));
        window.rows.insert(at, message);
        if window.rows.len() > MAX_CHANNEL_ROWS {
            window.rows.drain(..window.rows.len() - MAX_CHANNEL_ROWS);
            window.at_start = false;
            window.patched();
        } else {
            window.changed();
        }
    }

    /// A load that was to keep the rows whole failed: they stop being the present, take no live
    /// message and wait at their newer edge. Rows newer than `hole_after` may sit past messages
    /// that are missing, and go.
    pub(super) fn hold_back(&mut self, channel: &ChannelId, hole_after: Option<&MessageId>) {
        let window = self.entry(channel);
        if let Some(after) = hole_after {
            let held = window.rows.len();
            window.rows.retain(|m| !is_newer_id(&m.id, after));
            window.missed_live |= window.rows.len() != held;
        }
        if window.rows.is_empty() {
            window.at_start = false;
            window.error = Some(Edge::Latest);
        } else {
            window.error = Some(Edge::Newer);
        }
        window.loading = None;
        window.at_latest = false;
        window.held_back = true;
        window.patched();
    }

    /// Messages were missed by rows that stand elsewhere in the history.
    pub(super) fn note_missed(&mut self, channel: &ChannelId) {
        if let Some(window) = self.windows.get_mut(channel)
            && !window.missed_live
        {
            window.missed_live = true;
            window.changed();
        }
    }

    /// The whole message as it is now, in place of the row of the same id. The server names no
    /// reactors with it, so those already known are kept.
    pub(super) fn update_message(&mut self, channel: &ChannelId, mut message: Message) {
        self.edit_message(channel, &message.id.clone(), |held| {
            keep_reactors(&held.reactions, &mut message.reactions);
            message.missed_call |= held.missed_call;
            let changed = *held != message;
            *held = message;
            changed
        });
    }

    /// Takes a deleted message out, and its text out of the replies to it.
    pub(super) fn remove_message(&mut self, channel: &ChannelId, id: &MessageId) {
        let Some(window) = self.windows.get_mut(channel) else {
            return;
        };
        let mut changed = false;
        if let Some(at) = window.position(id) {
            window.rows.remove(at);
            changed = true;
        }
        let replies = window.rows.iter_mut().filter_map(|m| m.reply.as_mut());
        for reply in replies.filter(|reply| &reply.message_id == id) {
            changed |= original_deleted(reply);
        }
        if changed {
            window.changed();
        }
    }

    /// Changes a held row in place. `edit` answers whether it changed anything.
    pub(super) fn edit_message(
        &mut self,
        channel: &ChannelId,
        id: &MessageId,
        edit: impl FnOnce(&mut Message) -> bool,
    ) {
        if let Some(window) = self.windows.get_mut(channel)
            && let Some(at) = window.position(id)
            && edit(&mut window.rows[at])
        {
            window.changed();
        }
    }

    /// The channel's newest call reads as missed.
    pub(super) fn mark_missed_call(&mut self, channel: &ChannelId) {
        if let Some(window) = self.windows.get_mut(channel)
            && let Some(row) = window
                .rows
                .iter_mut()
                .rev()
                .find(|m| m.kind == MessageKind::CallStarted)
            && !row.missed_call
        {
            row.missed_call = true;
            window.changed();
        }
    }

    pub(super) fn forget(&mut self, channel: &ChannelId) {
        self.windows.remove(channel);
    }

    /// Empties every window, for a new session or none.
    pub(super) fn clear(&mut self) {
        for window in self.windows.values_mut() {
            if window.touched || !window.rows.is_empty() {
                *window = Window {
                    swaps: window.swaps + 1,
                    revision: window.revision + 1,
                    ..Window::new()
                };
            }
        }
    }
}
