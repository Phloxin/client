//! The bell (who joined the server, who mentioned us) and the inbox (one alert for each unread
//! DM). Both keep what arrived under Do Not Disturb, which holds back only the toast.

use std::collections::BTreeSet;

use pylon_call_api::{ChannelKind, Directory};
use pylon_chat_api::{ChannelId, ClientId, MessageId};

use super::dm::dm_others;
use super::popups::{Arrival, ArrivalKind};
use crate::chat::messages::{Cursors, is_newer_id};

/// The most notices the bell keeps.
pub const BELL_MAX: usize = 50;
/// How long the toast beside the bell or the inbox stays.
pub const TOAST_MS: u64 = 4_000;

/// What the bell and the inbox share: the unread count, the open panel and the toast.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Panel {
    unread: u32,
    open: bool,
    /// The entry on show and when it goes.
    toast: Option<(u64, u64)>,
    last_id: u64,
}

impl Panel {
    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    fn arrived(&mut self, id: u64, dnd: bool, now_ms: u64) {
        if !self.open {
            self.unread = self.unread.saturating_add(1);
        }
        if !dnd {
            self.toast = Some((id, now_ms.saturating_add(TOAST_MS)));
        }
    }

    fn set_open(&mut self, open: bool) {
        self.open = open;
        self.toast = None;
        if open {
            self.unread = 0;
        }
    }

    /// The entry the toast shows now: none while the panel is open.
    fn toast(&self, now_ms: u64) -> Option<u64> {
        self.toast
            .filter(|&(_, until)| !self.open && now_ms < until)
            .map(|(id, _)| id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub id: u64,
    /// Where a click goes; `None` when the notice cannot be clicked.
    pub channel: Option<ChannelId>,
    pub text: String,
    pub at_ms: u64,
}

/// The connection's notices, the newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bell {
    entries: Vec<Notice>,
    panel: Panel,
}

impl Bell {
    pub fn entries(&self) -> &[Notice] {
        &self.entries
    }

    pub fn unread(&self) -> u32 {
        self.panel.unread
    }

    pub fn is_open(&self) -> bool {
        self.panel.open
    }

    /// Opening clears the count.
    pub fn set_open(&mut self, open: bool) {
        self.panel.set_open(open);
    }

    pub fn toast(&self, now_ms: u64) -> Option<&Notice> {
        let id = self.panel.toast(now_ms)?;
        self.entries.iter().find(|notice| notice.id == id)
    }

    pub fn toast_ends_ms(&self) -> Option<u64> {
        self.panel.toast.map(|(_, until)| until)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.panel.toast = None;
        self.panel.unread = 0;
    }

    fn push(&mut self, channel: Option<ChannelId>, text: String, dnd: bool, now_ms: u64) {
        let id = self.panel.next_id();
        self.entries.insert(
            0,
            Notice {
                id,
                channel,
                text,
                at_ms: now_ms,
            },
        );
        self.entries.truncate(BELL_MAX);
        self.panel.arrived(id, dnd, now_ms);
    }

    /// Somebody made an account on the server.
    pub fn joined(&mut self, name: &str, dnd: bool, now_ms: u64) {
        let name = if name.is_empty() { "Someone" } else { name };
        self.push(None, format!("{name} joined the server."), dnd, now_ms);
    }

    /// A new message: a notice when somebody else named us or everybody, even in a chat on screen.
    pub fn message(
        &mut self,
        arrival: &Arrival<'_>,
        me: &ClientId,
        directory: &Directory,
        dnd: bool,
        now_ms: u64,
    ) {
        if arrival.author == me || !arrival.mentions_us(me) {
            return;
        }
        let name = directory
            .channels
            .iter()
            .find(|c| c.id == *arrival.channel)
            .map(|c| c.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("a channel");
        let text = format!("You were mentioned in {name}");
        self.push(Some(arrival.channel.clone()), text, dnd, now_ms);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertKind {
    /// A message, also one found unread at connect.
    DirectMessage,
    Poke,
    CallStarted,
    Poll,
    Activity,
    MissedCall,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub id: u64,
    pub channel: ChannelId,
    /// Who it is from: a DM not in the directory is opened by this.
    pub author: Option<ClientId>,
    pub kind: AlertKind,
    pub text: String,
    pub at_ms: u64,
}

/// What the inbox needs to know about a new message.
#[derive(Debug, Clone, Copy)]
pub struct InboxMessage<'a> {
    pub me: &'a ClientId,
    pub directory: &'a Directory,
    /// Its chat is on screen.
    pub reading: bool,
    /// The channel whose call we are in.
    pub in_call: Option<&'a ChannelId>,
    /// It is the text that came with a poll.
    pub poll_comment: bool,
    pub dnd: bool,
    pub now_ms: u64,
}

fn name_of<'a>(directory: &'a Directory, client: &ClientId) -> &'a str {
    directory
        .clients
        .get(client)
        .map(|c| c.name.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("Someone")
}

/// The chats of the alerts there were at one moment, each with how far it had been read:
/// what [`Inbox::read_since`] compares with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Waiting(Vec<(ChannelId, Option<MessageId>)>);

/// One alert for each unread DM, the newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inbox {
    alerts: Vec<Alert>,
    panel: Panel,
    /// What the unread count counts, one entry for each, with the chats whose alerts it stands
    /// for. It goes once all of them are read.
    counted: Vec<BTreeSet<ChannelId>>,
}

impl Inbox {
    pub fn alerts(&self) -> &[Alert] {
        &self.alerts
    }

    pub fn unread(&self) -> u32 {
        self.panel.unread
    }

    pub fn is_open(&self) -> bool {
        self.panel.open
    }

    /// Opening clears the count.
    pub fn set_open(&mut self, open: bool) {
        self.panel.set_open(open);
        if open {
            self.counted.clear();
        }
    }

    pub fn toast(&self, now_ms: u64) -> Option<&Alert> {
        let id = self.panel.toast(now_ms)?;
        self.alerts.iter().find(|alert| alert.id == id)
    }

    pub fn toast_ends_ms(&self) -> Option<u64> {
        self.panel.toast.map(|(_, until)| until)
    }

    pub fn clear(&mut self) {
        self.alerts.clear();
        self.panel.toast = None;
        self.panel.unread = 0;
        self.counted.clear();
    }

    /// News for the alerts of these chats: it counts unless the panel is open.
    fn arrived(&mut self, id: u64, chats: BTreeSet<ChannelId>, dnd: bool, now_ms: u64) {
        if !self.panel.open {
            self.counted.push(chats);
        }
        self.panel.arrived(id, dnd, now_ms);
    }

    fn push(&mut self, mut alert: Alert, dnd: bool) {
        alert.id = self.panel.next_id();
        self.alerts.retain(|held| held.channel != alert.channel);
        let chats = BTreeSet::from([alert.channel.clone()]);
        self.arrived(alert.id, chats, dnd, alert.at_ms);
        self.alerts.insert(0, alert);
    }

    /// A new message: an alert when somebody else wrote in a DM we are not reading. A call that
    /// ended raises none, and one that started only while we are not in it.
    pub fn message(&mut self, arrival: &Arrival<'_>, at: &InboxMessage<'_>) {
        let direct = at
            .directory
            .channels
            .iter()
            .any(|c| c.id == *arrival.channel && c.kind == ChannelKind::Direct);
        if !direct || arrival.author == at.me || at.reading || at.poll_comment {
            return;
        }
        let name = name_of(at.directory, arrival.author);
        let (kind, text) = match arrival.kind {
            ArrivalKind::CallEnded => return,
            ArrivalKind::CallStarted if at.in_call == Some(arrival.channel) => return,
            ArrivalKind::CallStarted => (AlertKind::CallStarted, format!("{name} started a call")),
            ArrivalKind::Poke => (AlertKind::Poke, format!("{name} poked you")),
            ArrivalKind::Activity { name: activity } => (
                AlertKind::Activity,
                format!("{name} started {}", activity.unwrap_or_default()),
            ),
            ArrivalKind::Poll { .. } => (AlertKind::Poll, format!("{name} sent a poll")),
            ArrivalKind::Default | ArrivalKind::Other => (
                AlertKind::DirectMessage,
                format!("{name} sent you a direct message"),
            ),
        };
        self.push(
            Alert {
                id: 0,
                channel: arrival.channel.clone(),
                author: Some(arrival.author.clone()),
                kind,
                text,
                at_ms: at.now_ms,
            },
            at.dnd,
        );
    }

    /// A ring that ran out, or whose call ended without us.
    pub fn missed_call(
        &mut self,
        channel: &ChannelId,
        caller: &ClientId,
        directory: &Directory,
        dnd: bool,
        now_ms: u64,
    ) {
        let name = name_of(directory, caller);
        self.push(
            Alert {
                id: 0,
                channel: channel.clone(),
                author: Some(caller.clone()),
                kind: AlertKind::MissedCall,
                text: format!("Missed call from {name}"),
                at_ms: now_ms,
            },
            dnd,
        );
    }

    /// The DMs found unread when the server's snapshot came: they go on top, in the place of
    /// what was held for them. One that was not listed counts as new.
    pub fn seed_unread(
        &mut self,
        directory: &Directory,
        me: &ClientId,
        is_unread: impl Fn(&ChannelId) -> bool,
        dnd: bool,
        now_ms: u64,
    ) {
        let mut seeded = Vec::new();
        let mut new = None;
        let mut unlisted = BTreeSet::new();
        for channel in &directory.channels {
            if channel.kind != ChannelKind::Direct || !is_unread(&channel.id) {
                continue;
            }
            let other = dm_others(channel, Some(me)).first().copied().cloned();
            let name = other
                .as_ref()
                .and_then(|id| directory.clients.get(id))
                .map(|c| c.name.as_str())
                .filter(|name| !name.is_empty())
                .or(Some(channel.name.as_str()).filter(|name| !name.is_empty()))
                .unwrap_or("Someone");
            let id = self.panel.next_id();
            if !self.alerts.iter().any(|a| a.channel == channel.id) {
                new.get_or_insert(id);
                unlisted.insert(channel.id.clone());
            }
            seeded.push(Alert {
                id,
                channel: channel.id.clone(),
                author: other,
                kind: AlertKind::DirectMessage,
                text: format!("{name} sent you a direct message"),
                at_ms: now_ms,
            });
        }
        self.alerts
            .retain(|held| !seeded.iter().any(|s| s.channel == held.channel));
        seeded.append(&mut self.alerts);
        self.alerts = seeded;
        if let Some(id) = new {
            self.arrived(id, unlisted, dnd, now_ms);
        }
    }

    /// Reading a DM removes its alert, and what the count held of it.
    pub fn read(&mut self, visible: impl Fn(&ChannelId) -> bool) {
        self.alerts.retain(|alert| !visible(&alert.channel));
        for chats in &mut self.counted {
            chats.retain(|channel| !visible(channel));
        }
        self.counted.retain(|chats| !chats.is_empty());
        self.panel.unread = u32::try_from(self.counted.len()).unwrap_or(u32::MAX);
    }

    /// The chats of the alerts there are now. Take it before a change to the messages.
    pub fn waiting(&self, cursors: &Cursors) -> Waiting {
        Waiting(
            self.alerts
                .iter()
                .map(|alert| &alert.channel)
                .map(|channel| (channel.clone(), cursors.read_state(channel).cloned()))
                .collect(),
        )
    }

    /// Takes away the alerts of the chats that were read since `waiting` was taken, wherever
    /// that was done: something newer than before is read and nothing newer is left. A message that
    /// was deleted is not one that was read. Tells whether an alert went.
    pub fn read_since(&mut self, waiting: &Waiting, cursors: &Cursors) -> bool {
        let read: BTreeSet<&ChannelId> = waiting
            .0
            .iter()
            .filter(|(channel, before)| {
                // A session that starts over holds no cursor, which says nothing was read.
                let further = cursors.read_state(channel).is_some_and(|now| {
                    let before = before.as_ref();
                    before.is_none_or(|before| is_newer_id(now, before))
                });
                further && !cursors.is_unread(channel)
            })
            .map(|(channel, _)| channel)
            .collect();
        if read.is_empty() {
            return false;
        }
        self.read(|channel| read.contains(channel));
        true
    }

    /// A click on an alert: the panel closes and the count is cleared. The alert goes when its
    /// chat comes on screen.
    pub fn open_alert(&mut self, id: u64) -> Option<Alert> {
        let alert = self.alerts.iter().find(|alert| alert.id == id)?.clone();
        self.set_open(false);
        self.panel.unread = 0;
        self.counted.clear();
        Some(alert)
    }
}
