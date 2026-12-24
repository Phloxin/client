//! Which pages of history are asked for, and what their answers do to the windows.
//!
//! A load of the newest page, a jump, a window dropped or a chat leaving the screen supersedes
//! every request still out for that chat: their answers are thrown away. Paging does not.

use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{ChannelId, ChatCommand, Message, MessageId, RequestError};

use super::cursor::is_newer_id;
use super::model::{ChatMessages, ChatNotice, ChatOutput};
use super::window::{AroundOptions, Edge, LoadKind, original_deleted};

/// How many pages forward are fetched after a load, for what came in live while it was out.
pub const CATCH_UP_ROUNDS: u32 = 3;

/// How long after each failure a load that keeps a chat's rows whole is asked for again, while the
/// chat is on screen. After the last, it waits for a retry by hand.
pub const RETRY_DELAYS_MS: [u64; 3] = [2_000, 5_000, 15_000];

/// What a failed load asks for again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Again {
    Latest,
    After(MessageId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Retry {
    pub what: Again,
    /// How often it was asked for again by itself.
    pub tries: usize,
    /// When it is next due. `None` until somebody says what time it is.
    pub due_ms: Option<u64>,
    /// It is on its way.
    pub out: bool,
}

/// How a jump's target is landed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpMode {
    /// On the message itself, which has to exist still.
    Message,
    /// Where the unread part starts. The target is the read cursor, which may name a deleted
    /// message.
    Unread,
}

/// A place the view has yet to scroll to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    pub message: MessageId,
    pub mode: JumpMode,
    /// The rows were replaced for it, rather than holding the target already.
    pub replaced: bool,
    /// Tells this landing from an earlier one on the same message.
    pub nonce: u64,
}

/// A chat's history bookkeeping beside its window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct History {
    /// Live messages seen.
    pub arrivals: u64,
    /// The load in flight that another would have to wait for or supersede. Catching up is not
    /// one.
    pub loading: Option<LoadKind>,
    /// The jump in flight dropped a newest page, or its chat is not kept live: if it comes to
    /// nothing the newest page is loaded.
    pub reload_after_jump: bool,
    /// Messages may be missing from the rows right after this one, while the load that closes the
    /// hole is out. Id 0: before every row.
    pub hole_after: Option<MessageId>,
    pub retry: Option<Retry>,
    /// Deleted while a page was out, which may have been read before.
    pub deleted: BTreeSet<MessageId>,
    /// Changed while a page was out, as they are now.
    pub updated: BTreeMap<MessageId, Message>,
    /// The rows held are from before messages, edits and reactions may have been missed: a page
    /// knows better than they do.
    pub outdated: bool,
    /// The chips of outdated rows that changed while a page was out.
    pub reacted: BTreeSet<(MessageId, String)>,
    /// When a page last came.
    pub page_at_ms: Option<u64>,
}

impl History {
    pub(super) fn may_miss_after(&mut self, after: MessageId) {
        if self
            .hole_after
            .as_ref()
            .is_none_or(|held| is_newer_id(held, &after))
        {
            self.hole_after = Some(after);
        }
    }
}

/// What a request still out was for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Purpose {
    Latest {
        arrivals: u64,
        held_newest: Option<MessageId>,
    },
    Older,
    Newer {
        arrivals: u64,
        /// A failed catch-up round asked for again, so a full page means what it did there.
        again: bool,
    },
    Around {
        mode: JumpMode,
        arrivals: u64,
    },
    CatchUp {
        round: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Request {
    pub channel: ChannelId,
    pub purpose: Purpose,
}

/// The cursor a page was asked from, as its answer names it.
pub(super) enum Page {
    Latest(Result<(Vec<Message>, bool), RequestError>),
    Older(MessageId, Result<(Vec<Message>, bool), RequestError>),
    Newer(MessageId, Result<(Vec<Message>, bool), RequestError>),
    Around(MessageId, Result<(Vec<Message>, bool, bool), RequestError>),
}

/// The newest of the cursor a page was asked from and the messages it brought.
fn newest_of(after: &MessageId, messages: &[Message]) -> MessageId {
    messages.iter().fold(after.clone(), |newest, m| {
        if is_newer_id(&m.id, &newest) {
            m.id.clone()
        } else {
            newest
        }
    })
}

impl ChatMessages {
    /// The list is near its top: the page before the oldest row. One request per chat at a time.
    pub fn load_older(&mut self, channel: &ChannelId) -> ChatOutput {
        let mut out = ChatOutput::default();
        if self.epoch().is_none() || self.history_of(channel).loading.is_some() {
            return out;
        }
        let Some(before) = self.feed.window(channel).oldest_id().cloned() else {
            return out;
        };
        self.history_of(channel).loading = Some(LoadKind::Older);
        self.feed.start_load(channel, LoadKind::Older);
        let req_id = self.request(channel, Purpose::Older);
        out.commands.push(ChatCommand::LoadOlder {
            req_id,
            channel: channel.clone(),
            before,
        });
        self.read_pass(&mut out);
        out
    }

    /// The list is near the bottom of rows that stop short of the present: the page after.
    pub fn load_newer(&mut self, channel: &ChannelId) -> ChatOutput {
        let mut out = ChatOutput::default();
        // Rows at the present are followed by live messages, and by catching up where one was
        // missed: a page from their end would say nothing about what is missing inside them.
        if self.epoch().is_none()
            || self.history_of(channel).loading.is_some()
            || self.window(channel).at_latest()
        {
            return out;
        }
        let Some(after) = self.feed.window(channel).newest_id().cloned() else {
            return out;
        };
        self.ask_newer(channel, after, false, &mut out);
        self.read_pass(&mut out);
        out
    }

    fn ask_newer(
        &mut self,
        channel: &ChannelId,
        after: MessageId,
        again: bool,
        out: &mut ChatOutput,
    ) {
        let history = self.history_of(channel);
        history.loading = Some(LoadKind::Newer);
        let arrivals = history.arrivals;
        self.feed.start_load(channel, LoadKind::Newer);
        let req_id = self.request(channel, Purpose::Newer { arrivals, again });
        out.commands.push(ChatCommand::LoadNewer {
            req_id,
            channel: channel.clone(),
            after,
        });
    }

    /// Back to the present from rows that stop short of it.
    pub fn jump_to_present(&mut self, channel: &ChannelId) -> ChatOutput {
        let mut out = ChatOutput::default();
        self.return_to_present(channel, &mut out);
        self.read_pass(&mut out);
        out
    }

    pub(super) fn return_to_present(&mut self, channel: &ChannelId, out: &mut ChatOutput) {
        if self.history_of(channel).loading != Some(LoadKind::Latest) {
            self.load_latest(channel, out);
        }
    }

    /// A failed load's retry by hand. At the edge of rows a failure took off the present it asks
    /// for what failed, and the waits start over.
    pub fn retry(&mut self, channel: &ChannelId, edge: Edge) -> ChatOutput {
        if edge != Edge::Older
            && self.window(channel).error() == Some(edge)
            && let Some(retry) = &mut self.history_of(channel).retry
        {
            retry.tries = 0;
            let mut out = ChatOutput::default();
            self.run_retry(channel, &mut out);
            self.read_pass(&mut out);
            return out;
        }
        match edge {
            Edge::Older => self.load_older(channel),
            Edge::Newer => self.load_newer(channel),
            Edge::Latest => {
                let mut out = ChatOutput::default();
                self.load_latest(channel, &mut out);
                self.read_pass(&mut out);
                out
            }
        }
    }

    /// When [`ChatMessages::run_due_retries`] next has something to do. Ask after every event: a
    /// wait starts when this is first asked after its failure. Only chats on screen wait.
    pub fn next_retry(&mut self, now_ms: u64) -> Option<u64> {
        self.epoch()?;
        let mut next: Option<u64> = None;
        for channel in &self.visible {
            let Some(history) = self.history.get_mut(channel) else {
                continue;
            };
            if history.loading.is_some() {
                continue;
            }
            let Some(retry) = history.retry.as_mut().filter(|r| !r.out) else {
                continue;
            };
            let Some(delay) = RETRY_DELAYS_MS.get(retry.tries) else {
                continue;
            };
            // A clock set back must not stretch the wait.
            let latest = now_ms.saturating_add(*delay);
            let due = retry.due_ms.map_or(latest, |due| due.min(latest));
            retry.due_ms = Some(due);
            next = Some(next.map_or(due, |n| n.min(due)));
        }
        next
    }

    /// Asks again for what is due.
    pub fn run_due_retries(&mut self, now_ms: u64) -> ChatOutput {
        let mut out = ChatOutput::default();
        if self.next_retry(now_ms).is_none_or(|due| due > now_ms) {
            return out;
        }
        let due: Vec<ChannelId> = self
            .visible
            .iter()
            .filter(|c| {
                self.history.get(*c).is_some_and(|h| {
                    h.loading.is_none()
                        && h.retry
                            .as_ref()
                            .is_some_and(|r| !r.out && r.due_ms.is_some_and(|due| due <= now_ms))
                })
            })
            .cloned()
            .collect();
        for channel in due {
            if let Some(retry) = &mut self.history_of(&channel).retry {
                retry.tries += 1;
            }
            self.run_retry(&channel, &mut out);
        }
        self.read_pass(&mut out);
        out
    }

    fn run_retry(&mut self, channel: &ChannelId, out: &mut ChatOutput) {
        if self.epoch().is_none() || self.history_of(channel).loading.is_some() {
            return;
        }
        self.supersede(channel);
        let Some(retry) = &mut self.history_of(channel).retry else {
            return;
        };
        retry.out = true;
        retry.due_ms = None;
        match retry.what.clone() {
            Again::Latest => self.ask_latest(channel, out),
            Again::After(after) => self.ask_newer(channel, after, true, out),
        }
    }

    /// Shows a chat at a message, or where its unread part starts. A message not held comes with
    /// the page around it. Call this before the chat is named to [`ChatMessages::set_chats`], so
    /// that it does not load the newest page first.
    pub fn jump_to(
        &mut self,
        channel: &ChannelId,
        target: &MessageId,
        mode: JumpMode,
    ) -> ChatOutput {
        let mut out = ChatOutput::default();
        if !self.known.contains(channel) {
            out.notices.push(ChatNotice::JumpChannelClosed);
            return out;
        }
        if self.epoch().is_none() {
            return out;
        }
        let window = self.feed.window(channel);
        let live = self.live.contains(channel);
        if window.message(target).is_some()
            && live
            && (self.visible.contains(channel) || window.at_latest())
        {
            self.land(channel, target.clone(), mode, false);
            return out;
        }
        self.supersede(channel);
        let history = self.history_of(channel);
        let arrivals = history.arrivals;
        history.reload_after_jump = history.loading == Some(LoadKind::Latest) || !live;
        history.loading = Some(LoadKind::Jump);
        self.feed.start_load(channel, LoadKind::Jump);
        let req_id = self.request(channel, Purpose::Around { mode, arrivals });
        out.commands.push(ChatCommand::LoadAround {
            req_id,
            channel: channel.clone(),
            around: target.clone(),
        });
        self.read_pass(&mut out);
        out
    }

    fn land(&mut self, channel: &ChannelId, message: MessageId, mode: JumpMode, replaced: bool) {
        self.landing_nonce += 1;
        self.landings.insert(
            channel.clone(),
            Landing {
                message,
                mode,
                replaced,
                nonce: self.landing_nonce,
            },
        );
    }

    pub(super) fn history_of(&mut self, channel: &ChannelId) -> &mut History {
        self.history.entry(channel.clone()).or_default()
    }

    /// Throws away the answers of everything still out for a chat.
    pub(super) fn supersede(&mut self, channel: &ChannelId) {
        self.requests.retain(|_, r| &r.channel != channel);
        if let Some(retry) = self.history.get_mut(channel).and_then(|h| h.retry.as_mut()) {
            retry.out = false;
            retry.due_ms = None;
        }
        self.forget_changes_when_quiet(channel);
    }

    pub(super) fn page_out(&self, channel: &ChannelId) -> bool {
        self.requests.values().any(|r| &r.channel == channel)
    }

    fn forget_changes_when_quiet(&mut self, channel: &ChannelId) {
        if !self.page_out(channel)
            && let Some(history) = self.history.get_mut(channel)
        {
            history.deleted.clear();
            history.updated.clear();
            history.reacted.clear();
        }
    }

    /// A message was deleted. A page out for its chat may have been read before.
    pub(super) fn note_deleted(&mut self, channel: &ChannelId, id: &MessageId) {
        if self.page_out(channel) {
            let history = self.history_of(channel);
            history.updated.remove(id);
            history.deleted.insert(id.clone());
        }
    }

    /// A message changed, after the change was applied to the rows. A page out for its chat may
    /// have been read before. `unheld` changes the copy of a message no row holds, or makes one.
    pub(super) fn note_changed(
        &mut self,
        channel: &ChannelId,
        id: &MessageId,
        unheld: impl FnOnce(Option<Message>) -> Option<Message>,
    ) {
        if !self.page_out(channel) {
            return;
        }
        let held = self.feed.window(channel).message(id).cloned();
        let history = self.history_of(channel);
        let before = history.updated.remove(id);
        if let Some(copy) = held.or_else(|| unheld(before)) {
            history.updated.insert(id.clone(), copy);
        }
    }

    /// A page without what was deleted while it was out, and with what changed meanwhile as it is
    /// now.
    fn current(&self, channel: &ChannelId, mut page: Vec<Message>) -> Vec<Message> {
        let Some(history) = self.history.get(channel) else {
            return page;
        };
        page.retain(|m| !history.deleted.contains(&m.id));
        for message in &mut page {
            if let Some(copy) = history.updated.get(&message.id) {
                let held = self.feed.window(channel).message(&message.id);
                *message = held.unwrap_or(copy).clone();
            }
            if let Some(reply) = &mut message.reply
                && history.deleted.contains(&reply.message_id)
            {
                original_deleted(reply);
            }
        }
        for (id, emoji) in &history.reacted {
            let held = self.feed.window(channel).message(id);
            let row = page.iter_mut().find(|m| &m.id == id);
            let (Some(held), Some(row)) = (held, row) else {
                continue;
            };
            let chip = held.reactions.iter().find(|r| &r.emoji == emoji).cloned();
            let at = row.reactions.iter().position(|r| &r.emoji == emoji);
            match (at, chip) {
                (Some(at), Some(chip)) => row.reactions[at] = chip,
                (Some(at), None) => drop(row.reactions.remove(at)),
                (None, Some(chip)) => row.reactions.push(chip),
                (None, None) => {}
            }
        }
        page
    }

    fn request(&mut self, channel: &ChannelId, purpose: Purpose) -> u64 {
        self.last_req_id += 1;
        self.requests.insert(
            self.last_req_id,
            Request {
                channel: channel.clone(),
                purpose,
            },
        );
        self.last_req_id
    }

    /// The newest page. It replaces what is held, apart from messages that arrive live meanwhile.
    pub(super) fn load_latest(&mut self, channel: &ChannelId, out: &mut ChatOutput) {
        if self.epoch().is_none() {
            return;
        }
        self.supersede(channel);
        self.history_of(channel).retry = None;
        self.ask_latest(channel, out);
    }

    fn ask_latest(&mut self, channel: &ChannelId, out: &mut ChatOutput) {
        let held_newest = self.feed.window(channel).newest_id().cloned();
        let history = self.history_of(channel);
        history.loading = Some(LoadKind::Latest);
        let arrivals = history.arrivals;
        self.feed.start_load(channel, LoadKind::Latest);
        let req_id = self.request(
            channel,
            Purpose::Latest {
                arrivals,
                held_newest,
            },
        );
        out.commands.push(ChatCommand::LoadLatest {
            req_id,
            channel: channel.clone(),
        });
    }

    /// Stops a jump and leaves the rows as they were. The caller sees to a hole the jump's start
    /// left open.
    pub(super) fn cancel_jump(&mut self, channel: &ChannelId) {
        self.supersede(channel);
        self.history_of(channel).loading = None;
        self.feed.fail_load(channel, None);
    }

    /// Forgets where the list was said to be: the rows under it are others now.
    pub(super) fn forget_bottom(&mut self, channel: &ChannelId) {
        self.panels.retain(|_, c| c != channel);
    }

    pub(super) fn drop_window(&mut self, channel: &ChannelId) {
        self.supersede(channel);
        let history = self.history_of(channel);
        history.loading = None;
        history.hole_after = None;
        history.retry = None;
        history.outdated = false;
        self.feed.drop_window(channel);
        self.forget_bottom(channel);
    }

    /// After a load that reaches the present: a live message that came in while it was out may be
    /// missing from it, so when any did, page forward from `after`. With `hole`, the rows took no
    /// live messages during the load, so one may be missing right after `after`.
    fn catch_up(
        &mut self,
        channel: &ChannelId,
        arrivals_before: u64,
        after: Option<MessageId>,
        hole: bool,
        out: &mut ChatOutput,
    ) {
        let history = self.history_of(channel);
        if history.arrivals == arrivals_before {
            return;
        }
        if hole {
            history.may_miss_after(after.clone().unwrap_or_else(|| MessageId::from(0)));
        }
        match after {
            None => self.load_latest(channel, out),
            Some(after) => self.catch_up_round(channel, after, 1, out),
        }
    }

    /// A load that was to keep the rows whole failed. Rows shown as the present stop being it and
    /// the load is asked for again later. `false`: they made no such claim, and nothing is done.
    fn lose_present(&mut self, channel: &ChannelId, again: Again) -> bool {
        let window = self.feed.window(channel);
        let present = window.at_latest && (!window.rows.is_empty() || window.at_start);
        if !present && !window.held_back {
            return false;
        }
        // A page after the newest row, asked while the rows were longer, would not join them.
        self.supersede(channel);
        let history = self.history_of(channel);
        history.loading = None;
        let hole_after = history.hole_after.take();
        self.feed.hold_back(channel, hole_after.as_ref());
        let what = if self.feed.window(channel).rows().is_empty() {
            Again::Latest
        } else {
            again
        };
        let history = self.history_of(channel);
        let tries = history.retry.as_ref().map_or(0, |r| r.tries);
        history.retry = Some(Retry {
            what,
            tries,
            due_ms: None,
            out: false,
        });
        true
    }

    fn catch_up_round(
        &mut self,
        channel: &ChannelId,
        after: MessageId,
        round: u32,
        out: &mut ChatOutput,
    ) {
        let req_id = self.request(channel, Purpose::CatchUp { round });
        out.commands.push(ChatCommand::LoadNewer {
            req_id,
            channel: channel.clone(),
            after,
        });
    }

    /// An answer to one of the four loads. One that was superseded, or that was never asked for,
    /// changes nothing.
    pub(super) fn page(
        &mut self,
        req_id: u64,
        channel: ChannelId,
        page: Page,
        out: &mut ChatOutput,
    ) {
        let asked = self.requests.get(&req_id).is_some_and(|r| {
            r.channel == channel
                && matches!(
                    (&r.purpose, &page),
                    (Purpose::Latest { .. }, Page::Latest(_))
                        | (Purpose::Older, Page::Older(..))
                        | (
                            Purpose::Newer { .. } | Purpose::CatchUp { .. },
                            Page::Newer(..)
                        )
                        | (Purpose::Around { .. }, Page::Around(..))
                )
        });
        if !asked {
            return;
        }
        let Some(request) = self.requests.remove(&req_id) else {
            return;
        };
        let page = match page {
            Page::Latest(r) => Page::Latest(r.map(|(m, s)| (self.current(&channel, m), s))),
            Page::Older(c, r) => Page::Older(c, r.map(|(m, s)| (self.current(&channel, m), s))),
            Page::Newer(c, r) => Page::Newer(c, r.map(|(m, s)| (self.current(&channel, m), s))),
            Page::Around(c, r) => {
                Page::Around(c, r.map(|(m, s, l)| (self.current(&channel, m), s, l)))
            }
        };
        let came = match &page {
            Page::Latest(r) | Page::Older(_, r) | Page::Newer(_, r) => r.is_ok(),
            Page::Around(_, r) => r.is_ok(),
        };
        if came {
            let now_ms = self.now_ms;
            self.history_of(&channel).page_at_ms = Some(now_ms);
        }
        match (request.purpose, page) {
            (
                Purpose::Latest {
                    arrivals,
                    held_newest,
                },
                Page::Latest(result),
            ) => self.latest_page(&channel, result, arrivals, held_newest, out),
            (Purpose::Older, Page::Older(before, result)) => {
                self.history_of(&channel).loading = None;
                match result {
                    Ok((messages, at_start)) => {
                        self.feed
                            .apply_older_page(&channel, messages, &before, at_start);
                    }
                    Err(_) => self.feed.fail_load(&channel, Some(Edge::Older)),
                }
            }
            (Purpose::Newer { arrivals, again }, Page::Newer(after, result)) => {
                self.newer_page(&channel, after, result, arrivals, again, out)
            }
            (Purpose::CatchUp { round }, Page::Newer(after, result)) => match result {
                Ok((messages, at_latest)) => {
                    self.caught_up_page(&channel, messages, after, at_latest, round, out)
                }
                Err(_) => {
                    self.lose_present(&channel, Again::After(after));
                }
            },
            (Purpose::Around { mode, arrivals }, Page::Around(target, result)) => {
                self.around_page(&channel, target, result, mode, arrivals, out)
            }
            _ => {}
        }
        // Whether the page counted those already is not told.
        if came {
            for (message, emoji) in std::mem::take(&mut self.history_of(&channel).reacted) {
                self.ask_recount(&channel, &message, &emoji, out);
            }
        }
        self.forget_changes_when_quiet(&channel);
    }

    fn newer_page(
        &mut self,
        channel: &ChannelId,
        after: MessageId,
        result: Result<(Vec<Message>, bool), RequestError>,
        arrivals: u64,
        again: bool,
        out: &mut ChatOutput,
    ) {
        self.history_of(channel).loading = None;
        match result {
            Ok((_, false)) if again => self.load_latest(channel, out),
            Ok((messages, at_latest)) => {
                let newest = newest_of(&after, &messages);
                self.feed
                    .apply_newer_page(channel, messages, &after, at_latest);
                let history = self.history_of(channel);
                history.retry = None;
                if at_latest {
                    history.hole_after = None;
                    self.catch_up(channel, arrivals, Some(newest), true, out);
                }
            }
            Err(_) => {
                if !(again && self.lose_present(channel, Again::After(after))) {
                    self.feed.fail_load(channel, Some(Edge::Newer));
                }
            }
        }
    }

    fn latest_page(
        &mut self,
        channel: &ChannelId,
        result: Result<(Vec<Message>, bool), RequestError>,
        arrivals: u64,
        held_newest: Option<MessageId>,
        out: &mut ChatOutput,
    ) {
        self.history_of(channel).loading = None;
        match result {
            Ok((messages, at_start)) => {
                let history = self.history_of(channel);
                history.hole_after = None;
                history.retry = None;
                history.outdated = false;
                let window = self.feed.window(channel);
                let swaps = window.swaps();
                let was_off = !window.at_latest();
                self.feed
                    .apply_latest_page(channel, messages, at_start, held_newest.as_ref());
                if self.feed.window(channel).swaps() != swaps {
                    self.forget_bottom(channel);
                }
                let newest = self.feed.window(channel).newest_id().cloned();
                self.catch_up(channel, arrivals, newest, was_off, out);
            }
            Err(error) => {
                let has_rows = self.feed.window(channel).newest_id().is_some();
                // Said once: not again for each time it is asked for by itself.
                let by_itself = self
                    .history_of(channel)
                    .retry
                    .as_ref()
                    .is_some_and(|r| r.out);
                if !self.lose_present(channel, Again::Latest) {
                    self.feed
                        .fail_load(channel, (!has_rows).then_some(Edge::Latest));
                }
                if has_rows && !by_itself {
                    out.notices.push(ChatNotice::LatestLoadFailed {
                        channel: channel.clone(),
                        error,
                    });
                }
            }
        }
    }

    fn caught_up_page(
        &mut self,
        channel: &ChannelId,
        messages: Vec<Message>,
        after: MessageId,
        at_latest: bool,
        round: u32,
        out: &mut ChatOutput,
    ) {
        // A full page would leave the window short of the present, where live messages are not
        // taken: a fresh newest page is asked for instead.
        if !at_latest {
            self.load_latest(channel, out);
            return;
        }
        let more = !messages.is_empty() && round < CATCH_UP_ROUNDS;
        let next = newest_of(&after, &messages);
        let history = self.history_of(channel);
        history.hole_after = None;
        history.retry = None;
        self.feed.apply_newer_page(channel, messages, &after, true);
        if more {
            self.catch_up_round(channel, next, round + 1, out);
        }
    }

    fn around_page(
        &mut self,
        channel: &ChannelId,
        target: MessageId,
        result: Result<(Vec<Message>, bool, bool), RequestError>,
        mode: JumpMode,
        arrivals: u64,
        out: &mut ChatOutput,
    ) {
        match result {
            Ok((messages, at_start, at_latest)) => {
                if mode != JumpMode::Unread && !messages.iter().any(|m| m.id == target) {
                    self.give_up_jump(channel, out);
                    out.notices.push(ChatNotice::JumpTargetGone);
                    return;
                }
                let history = self.history_of(channel);
                history.loading = None;
                let arrived_live = history.arrivals != arrivals;
                let empty = messages.is_empty();
                self.feed.apply_around_page(
                    channel,
                    messages,
                    &target,
                    at_start,
                    at_latest,
                    AroundOptions {
                        any_target: true,
                        arrived_live,
                    },
                );
                self.forget_bottom(channel);
                let history = self.history_of(channel);
                history.hole_after = None;
                history.retry = None;
                history.outdated = false;
                if !empty {
                    self.land(channel, target, mode, true);
                }
                if at_latest {
                    let newest = self.feed.window(channel).newest_id().cloned();
                    self.catch_up(channel, arrivals, newest, true, out);
                }
            }
            Err(error) => {
                self.give_up_jump(channel, out);
                out.notices.push(match error {
                    RequestError::Refused { status: 404, .. } => ChatNotice::JumpChannelClosed,
                    error => ChatNotice::JumpFailed(error),
                });
            }
        }
    }

    fn give_up_jump(&mut self, channel: &ChannelId, out: &mut ChatOutput) {
        let history = self.history_of(channel);
        history.loading = None;
        // The jump may have cancelled the load that was closing a hole.
        let reload = history.reload_after_jump || history.hole_after.is_some();
        self.feed.fail_load(channel, None);
        if reload {
            self.load_latest(channel, out);
        }
    }
}
