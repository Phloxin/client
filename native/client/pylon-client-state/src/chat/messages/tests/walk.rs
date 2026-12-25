//! A long random walk against a stand-in server: pages are read when asked for and delivered
//! later in any order, while messages come and go, chats open and close, and sessions drop.
//! The seed is fixed, so a failure repeats.

use std::collections::{BTreeMap, BTreeSet};

use pylon_chat_api::{ChannelId, ChatCommand, ChatEvent, Message, MessageId, RequestError};

use super::support::*;
use crate::chat::messages::history::Purpose;
use crate::chat::messages::{
    ChatMessages, ChatOutput, Edge, JumpMode, LoadKind, MAX_CHANNEL_ROWS, PAGE_SIZE,
};

const STEPS: usize = 10_000;
const CHANNELS: u64 = 3;

/// xorshift64.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// What the server has, and the answers it has written but not yet delivered.
struct Server {
    /// Each channel's message ids.
    history: BTreeMap<ChannelId, BTreeSet<u64>>,
    next_id: u64,
    /// How often each message was edited.
    edits: BTreeMap<u64, u32>,
    out: Vec<(u64, ChatEvent)>,
}

impl Server {
    fn last(&self, channel: &ChannelId) -> Option<MessageId> {
        self.history[channel].last().map(|n| id(*n))
    }

    fn create(&mut self, channel: &ChannelId, author: u64) -> Message {
        self.next_id += 1;
        self.history
            .entry(channel.clone())
            .or_default()
            .insert(self.next_id);
        by(channel, self.next_id, author)
    }

    /// The message as it is now.
    fn message(&self, channel: &ChannelId, n: u64) -> Message {
        let mut message = msg(channel, n);
        if let Some(edits) = self.edits.get(&n) {
            message.content = format!("m{n} edited {edits}");
        }
        message
    }

    /// One of the newest messages of a channel, which are the ones likely to be held.
    fn recent(&self, channel: &ChannelId, back: u64) -> Option<u64> {
        let all = &self.history[channel];
        let back = back % 60.min(all.len().max(1) as u64);
        all.iter().rev().nth(back as usize).copied()
    }

    /// Newest first.
    fn page(&self, channel: &ChannelId, ids: Vec<u64>) -> Vec<Message> {
        let mut page: Vec<Message> = ids.into_iter().map(|n| self.message(channel, n)).collect();
        page.reverse();
        page
    }

    /// Reads the answer to a load now.
    fn ask(&mut self, epoch: u64, command: &ChatCommand) {
        let event = match command {
            ChatCommand::LoadLatest { req_id, channel } => {
                let all = &self.history[channel];
                let mut ids: Vec<u64> = all.iter().rev().take(PAGE_SIZE).copied().collect();
                ids.reverse();
                let end = ids.len() < PAGE_SIZE;
                ChatEvent::LatestPage {
                    req_id: *req_id,
                    channel: channel.clone(),
                    result: Ok((self.page(channel, ids), end)),
                }
            }
            ChatCommand::LoadOlder {
                req_id,
                channel,
                before,
            } => {
                let n = before.as_u64().unwrap_or_default();
                let all = &self.history[channel];
                let mut ids: Vec<u64> = all.range(..n).rev().take(PAGE_SIZE).copied().collect();
                ids.reverse();
                let end = ids.len() < PAGE_SIZE;
                ChatEvent::OlderPage {
                    req_id: *req_id,
                    channel: channel.clone(),
                    before: before.clone(),
                    result: Ok((self.page(channel, ids), end)),
                }
            }
            ChatCommand::LoadNewer {
                req_id,
                channel,
                after,
            } => {
                let n = after.as_u64().unwrap_or_default();
                let all = &self.history[channel];
                let ids: Vec<u64> = all.range(n + 1..).take(PAGE_SIZE).copied().collect();
                let end = ids.len() < PAGE_SIZE;
                ChatEvent::NewerPage {
                    req_id: *req_id,
                    channel: channel.clone(),
                    after: after.clone(),
                    result: Ok((self.page(channel, ids), end)),
                }
            }
            ChatCommand::LoadAround {
                req_id,
                channel,
                around,
            } => {
                let n = around.as_u64().unwrap_or_default();
                let all = &self.history[channel];
                // Half on each side of the target, the one filling what the other cannot, as the
                // server does it: a page is short only when the channel is.
                let mut newer: Vec<u64> = all.range(n + 1..).take(PAGE_SIZE).copied().collect();
                let mut older: Vec<u64> = all.range(..=n).rev().take(PAGE_SIZE).copied().collect();
                let mut newer_take = newer.len().min(PAGE_SIZE / 2);
                let older_take = older.len().min(PAGE_SIZE - newer_take);
                if older_take < PAGE_SIZE - newer_take {
                    newer_take = newer.len().min(PAGE_SIZE - older_take);
                }
                newer.truncate(newer_take);
                older.truncate(older_take);
                older.reverse();
                older.extend(newer);
                let ids = older;
                let end = ids.len() < PAGE_SIZE;
                ChatEvent::AroundPage {
                    req_id: *req_id,
                    channel: channel.clone(),
                    around: around.clone(),
                    result: Ok((self.page(channel, ids), end, end)),
                }
            }
            _ => return,
        };
        self.out.push((epoch, event));
    }
}

#[derive(Default)]
struct Seen {
    trims: usize,
    superseded: usize,
    jumps: usize,
    catch_ups: usize,
    acks: usize,
    quiet_checks: usize,
    reactions: usize,
    failures: usize,
    held_back: usize,
    retries: usize,
}

struct Walk {
    rng: Rng,
    chat: ChatMessages,
    server: Server,
    epoch: u64,
    /// The highest id each channel ever had.
    high: BTreeMap<ChannelId, u64>,
    now_ms: u64,
    seen: Seen,
}

fn request(event: &ChatEvent) -> Option<u64> {
    match event {
        ChatEvent::LatestPage { req_id, .. }
        | ChatEvent::OlderPage { req_id, .. }
        | ChatEvent::NewerPage { req_id, .. }
        | ChatEvent::AroundPage { req_id, .. } => Some(*req_id),
        _ => None,
    }
}

fn failed(mut event: ChatEvent) -> ChatEvent {
    let gone = || RequestError::NoAnswer("gone".to_owned());
    match &mut event {
        ChatEvent::LatestPage { result, .. }
        | ChatEvent::OlderPage { result, .. }
        | ChatEvent::NewerPage { result, .. } => *result = Err(gone()),
        ChatEvent::AroundPage { result, .. } => *result = Err(gone()),
        _ => {}
    }
    event
}

impl Walk {
    fn channel(&mut self) -> ChannelId {
        // Half of everything goes to the first, so that it grows long enough to be trimmed.
        chan(if self.rng.below(2) == 0 {
            1
        } else {
            2 + self.rng.below(CHANNELS - 1)
        })
    }

    fn take(&mut self, out: ChatOutput) {
        for command in &out.commands {
            if let ChatCommand::AckRead {
                channel,
                last_message_id,
            } = command
            {
                assert_eq!(
                    last_message_id.as_ref(),
                    self.chat.cursors().last_message(channel),
                    "an ack names the channel's newest message"
                );
                self.seen.acks += 1;
            }
            if let ChatCommand::LoadNewer { req_id, .. } = command
                && matches!(
                    self.chat.requests.get(req_id).map(|r| &r.purpose),
                    Some(Purpose::CatchUp { .. })
                )
            {
                self.seen.catch_ups += 1;
            }
            self.server.ask(self.epoch, command);
        }
    }

    fn send(&mut self, event: ChatEvent) {
        let out = self.chat.handle(self.epoch, event);
        self.take(out);
    }

    fn open_session(&mut self) {
        self.epoch += 1;
        self.send(ChatEvent::SessionOpened { me: client(1) });
        let out = self
            .chat
            .set_known_channels(set(&[chan(1), chan(2), chan(3)]));
        self.take(out);
        self.ready(false);
    }

    fn ready(&mut self, was_resync: bool) {
        let read: Vec<(ChannelId, Option<u64>)> = (1..=CHANNELS)
            .map(|c| {
                let read = self.chat.cursors().read_state(&chan(c));
                (chan(c), read.and_then(|n| n.as_u64()))
            })
            .collect();
        let last = (1..=CHANNELS)
            .map(|c| (chan(c), self.server.history[&chan(c)].last().copied()))
            .collect::<Vec<_>>();
        self.send(ChatEvent::ReadyChat {
            was_resync,
            read_states: cursor_map(&read),
            channel_last_message: cursor_map(&last),
            extras: Default::default(),
            rooms: Vec::new(),
            server_clock_offset_ms: None,
        });
    }

    /// A live message, checking that a trim leaves the newest rows of what there was.
    fn create(&mut self) {
        let channel = self.channel();
        let author = 1 + self.rng.below(2);
        let message = self.server.create(&channel, author);
        let n = self.server.next_id;
        self.high.insert(channel.clone(), n);
        let window = self.chat.window(&channel);
        let attached = window.at_latest();
        let mut expected = ids(window.rows());
        self.send(ChatEvent::MessageCreated(message));
        if attached {
            expected.push(n);
            expected.sort_unstable();
            if expected.len() > MAX_CHANNEL_ROWS {
                expected.drain(..expected.len() - MAX_CHANNEL_ROWS);
                assert!(!self.chat.window(&channel).at_start());
                self.seen.trims += 1;
            }
        }
        assert_eq!(ids(self.chat.window(&channel).rows()), expected);
    }

    fn delete(&mut self) {
        let channel = self.channel();
        let back = self.rng.below(60);
        let Some(n) = self.server.recent(&channel, back) else {
            return;
        };
        self.server
            .history
            .entry(channel.clone())
            .or_default()
            .remove(&n);
        let last_message_id = self.server.last(&channel);
        self.send(ChatEvent::MessageDeleted {
            channel,
            message_id: id(n),
            last_message_id,
        });
    }

    fn edit(&mut self) {
        let channel = self.channel();
        let back = self.rng.below(60);
        let Some(n) = self.server.recent(&channel, back) else {
            return;
        };
        *self.server.edits.entry(n).or_default() += 1;
        let message = self.server.message(&channel, n);
        self.send(ChatEvent::MessageUpdated { channel, message });
    }

    fn deliver(&mut self) {
        if self.server.out.is_empty() {
            return;
        }
        let at = self.rng.below(self.server.out.len() as u64) as usize;
        let (epoch, mut event) = self.server.out.swap_remove(at);
        let purpose = request(&event).and_then(|req| self.chat.requests.get(&req));
        if purpose.is_none() || epoch != self.epoch {
            self.seen.superseded += 1;
        }
        let live = purpose.is_some() && epoch == self.epoch;
        if self.rng.below(6) == 0 {
            event = failed(event);
            self.seen.failures += usize::from(live);
        }
        // Now and then the same answer comes again later.
        if self.rng.below(20) == 0 {
            self.server.out.push((epoch, event.clone()));
        }
        let held_back = self.held_back();
        let out = self.chat.handle(epoch, event);
        self.seen.held_back += self.held_back().saturating_sub(held_back);
        self.take(out);
    }

    fn held_back(&self) -> usize {
        (1..=CHANNELS)
            .filter(|c| self.chat.window(&chan(*c)).held_back)
            .count()
    }

    /// Some seconds pass, and whatever is due is asked for again.
    fn wait(&mut self) {
        self.now_ms += self.rng.below(20_000);
        if let Some(due) = self.chat.next_retry(self.now_ms) {
            assert!(due <= self.now_ms + 15_000);
        }
        let out = self.chat.run_due_retries(self.now_ms);
        self.seen.retries += out.commands.len();
        self.take(out);
    }

    /// Something the person at the window does.
    fn act(&mut self) {
        let channel = self.channel();
        let out = match self.rng.below(24) {
            0 => {
                let mut visible: BTreeSet<ChannelId> = (self.rng.below(2) == 0)
                    .then(|| chan(1))
                    .into_iter()
                    .collect();
                for c in 1..=CHANNELS {
                    if self.rng.below(3) == 0 {
                        visible.insert(chan(c));
                    }
                }
                let voice = (self.rng.below(2) == 0).then(|| chan(1));
                self.chat.set_chats(visible, voice.as_ref())
            }
            1 => {
                let focused = self.rng.below(4) != 0;
                self.chat.set_focused(focused)
            }
            2..=4 => {
                let at_bottom = self.rng.below(4) != 0;
                self.chat
                    .set_at_bottom(channel.as_u64().unwrap_or(0), &channel, at_bottom)
            }
            5..=12 => self.chat.load_older(&channel),
            13 | 14 => self.chat.load_newer(&channel),
            15 => {
                if self.rng.below(5) != 0 {
                    return;
                }
                let target = 90 + self.rng.below(self.server.next_id - 89);
                let mode = if self.rng.below(2) == 0 {
                    JumpMode::Message
                } else {
                    JumpMode::Unread
                };
                let out = self.chat.jump_to(&channel, &id(target), mode);
                if !out.commands.is_empty() {
                    self.seen.jumps += 1;
                }
                out
            }
            16 => self.chat.jump_to_present(&channel),
            17 => {
                let edge = [Edge::Older, Edge::Newer, Edge::Latest][self.rng.below(3) as usize];
                if self.chat.window(&channel).error() != Some(edge) {
                    return;
                }
                self.chat.retry(&channel, edge)
            }
            18 => self.chat.mark_read(&channel),
            19 => match self.chat.marker(&channel).map(|m| m.after.clone()) {
                Some(after) => self.chat.marker_seen(&channel, &after),
                None => return,
            },
            20 => self.chat.prepare_send(&channel),
            21 => {
                let Some(row) = self.chat.window(&channel).rows().last() else {
                    return;
                };
                let row = row.id.clone();
                self.seen.reactions += 1;
                self.chat.toggle_reaction(&channel, &row, "👍")
            }
            22 => {
                self.chat.open_search(&channel);
                self.chat.set_search_query(&channel, "1");
                self.chat.step_search(&channel, -1);
                return;
            }
            _ => self.chat.typed(&channel, self.server.next_id * 1_000),
        };
        self.take(out);
    }

    /// Holds after every step.
    fn check(&self) {
        for c in 1..=CHANNELS {
            let channel = chan(c);
            let rows = ids(self.chat.window(&channel).rows());
            assert!(
                rows.windows(2).all(|w| w[0] < w[1]),
                "no message twice, oldest first: {rows:?}"
            );
            // A load that is marked as out has a request behind it, so none can stick.
            let loading = self.chat.history.get(&channel).and_then(|h| h.loading);
            let asked = self.chat.requests.values().any(|r| {
                r.channel == channel
                    && matches!(
                        (&r.purpose, loading),
                        (Purpose::Latest { .. }, Some(LoadKind::Latest))
                            | (Purpose::Older, Some(LoadKind::Older))
                            | (Purpose::Newer { .. }, Some(LoadKind::Newer))
                            | (Purpose::Around { .. }, Some(LoadKind::Jump))
                    )
            });
            assert_eq!(loading.is_some(), asked, "channel {c}: {loading:?}");
            let shown = self.chat.window(&channel).loading();
            assert!(shown.is_none() || shown == loading, "{shown:?} {loading:?}");
            let high = self.high[&channel];
            let cursors = self.chat.cursors();
            for held in [cursors.read_state(&channel), cursors.last_message(&channel)] {
                assert!(held.and_then(|n| n.as_u64()).is_none_or(|n| n <= high));
            }
            if let Some(search) = self.chat.search(&channel) {
                assert!(search.current.is_none_or(|m| search.matches.contains(&m)));
            }
        }
    }

    /// With every answer delivered, what a window holds has no holes: each of the server's
    /// messages between its ends is in it. It holds nothing the server does not, each as it is
    /// now, and one that claims the present ends with the newest.
    fn check_quiet(&mut self) {
        while !self.server.out.is_empty() {
            self.deliver();
            self.check();
        }
        for c in 1..=CHANNELS {
            let channel = chan(c);
            let window = self.chat.window(&channel);
            let rows: BTreeSet<u64> = ids(window.rows()).into_iter().collect();
            let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
                continue;
            };
            let all = &self.server.history[&channel];
            for n in all.range(*first..=*last) {
                assert!(rows.contains(n), "channel {c} lacks {n}");
            }
            for row in window.rows() {
                let n = row.id.as_u64().unwrap_or_default();
                assert!(all.contains(&n), "channel {c} still holds {n}");
                assert_eq!(
                    row.content,
                    self.server.message(&channel, n).content,
                    "channel {c}"
                );
            }
            if window.at_latest() && window.loading().is_none() {
                assert_eq!(
                    Some(last),
                    all.last(),
                    "channel {c} shows an old end as the present"
                );
            }
        }
        self.seen.quiet_checks += 1;
    }
}

fn walk(seed: u64) -> Seen {
    let mut server = Server {
        history: BTreeMap::new(),
        // Low enough that ids pass from two digits to three and four.
        next_id: 90,
        edits: BTreeMap::new(),
        out: Vec::new(),
    };
    for c in 1..=CHANNELS {
        server.history.insert(chan(c), BTreeSet::new());
    }
    let mut high = BTreeMap::new();
    for n in 0..700 {
        let channel = chan(1 + n % CHANNELS);
        server.create(&channel, 2);
        high.insert(channel, server.next_id);
    }
    let mut walk = Walk {
        rng: Rng(seed),
        chat: ChatMessages::new(),
        server,
        epoch: 0,
        high,
        now_ms: 0,
        seen: Seen::default(),
    };
    walk.open_session();
    let out = walk.chat.set_focused(true);
    walk.take(out);
    let out = walk.chat.set_chats(set(&[chan(1)]), None);
    walk.take(out);
    for step in 0..STEPS {
        match walk.rng.below(1000) {
            0..=299 => walk.create(),
            300..=339 => walk.delete(),
            340..=379 => walk.edit(),
            380..=639 => walk.deliver(),
            640..=969 => walk.act(),
            970..=996 => walk.wait(),
            997 => {
                // The connection dropped and missed some messages.
                for _ in 0..walk.rng.below(8) {
                    let channel = walk.channel();
                    walk.server.create(&channel, 2);
                    walk.high.insert(channel, walk.server.next_id);
                }
                walk.ready(true);
            }
            998 if walk.rng.below(3) == 0 => {
                walk.send(ChatEvent::SessionClosed);
                walk.open_session();
            }
            _ => {
                let channel = walk.channel();
                let before = format!("{:?}", walk.chat);
                let stray = msg(&channel, 1);
                let epoch = walk.epoch + 1;
                walk.chat.handle(epoch, ChatEvent::MessageCreated(stray));
                assert_eq!(format!("{:?}", walk.chat), before);
            }
        }
        walk.check();
        if step % 100 == 99 {
            walk.check_quiet();
        }
    }
    walk.check_quiet();
    walk.seen
}

#[test]
fn ten_thousand_random_steps_keep_the_windows_and_cursors_sound() {
    let mut total = Seen::default();
    for seed in [1, 0x9e37_79b9_7f4a_7c15, 20_261_223] {
        let seen = walk(seed);
        total.trims += seen.trims;
        total.superseded += seen.superseded;
        total.jumps += seen.jumps;
        total.catch_ups += seen.catch_ups;
        total.acks += seen.acks;
        total.quiet_checks += seen.quiet_checks;
        total.reactions += seen.reactions;
        total.failures += seen.failures;
        total.held_back += seen.held_back;
        total.retries += seen.retries;
    }
    println!(
        "failures {} held back {} retries {}",
        total.failures, total.held_back, total.retries
    );
    println!(
        "trims {} superseded {} jumps {} catch-ups {} acks {} quiet checks {} reactions {}",
        total.trims,
        total.superseded,
        total.jumps,
        total.catch_ups,
        total.acks,
        total.quiet_checks,
        total.reactions
    );
    // The walk reached what it is there to shake.
    assert!(total.trims > 0 && total.superseded > 0 && total.jumps > 0);
    assert!(total.catch_ups > 0 && total.acks > 0 && total.reactions > 0);
    assert!(total.failures > 0 && total.held_back > 0 && total.retries > 0);
    assert_eq!(total.quiet_checks, 303);
}
