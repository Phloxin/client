//! The server's traffic: who came and went, who was removed, which channels were made and
//! deleted. It lasts as long as the connection.

use std::collections::VecDeque;

use pylon_call_api::{ClientId, Presence};

/// The most entries kept.
pub const TRAFFIC_MAX: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrafficSubject {
    /// Drawn with a dot that says whether they are here.
    Member {
        client: ClientId,
        online: bool,
    },
    Channel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrafficAction {
    CameOnline,
    WentOffline,
    Kicked,
    Banned,
    Created,
    Deleted,
}

impl TrafficAction {
    pub fn text(self) -> &'static str {
        match self {
            Self::CameOnline => "came online",
            Self::WentOffline => "went offline",
            Self::Kicked => "was kicked",
            Self::Banned => "was banned",
            Self::Created => "was created",
            Self::Deleted => "was deleted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrafficEntry {
    pub id: u64,
    pub subject: TrafficSubject,
    pub name: String,
    pub action: TrafficAction,
    pub at_ms: u64,
}

/// The entries, the oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrafficLog {
    entries: VecDeque<TrafficEntry>,
    last_id: u64,
}

impl TrafficLog {
    pub fn entries(&self) -> impl ExactSizeIterator<Item = &TrafficEntry> + DoubleEndedIterator {
        self.entries.iter()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn push(&mut self, subject: TrafficSubject, name: &str, action: TrafficAction, at_ms: u64) {
        let stand_in = match subject {
            TrafficSubject::Member { .. } => "Someone",
            TrafficSubject::Channel => "A channel",
        };
        self.last_id += 1;
        self.entries.push_back(TrafficEntry {
            id: self.last_id,
            subject,
            name: if name.is_empty() { stand_in } else { name }.to_owned(),
            action,
            at_ms,
        });
        while self.entries.len() > TRAFFIC_MAX {
            self.entries.pop_front();
        }
    }

    /// Somebody else's status changed. Written when they cross between offline and here; one who
    /// goes invisible reads as going offline.
    pub fn presence(
        &mut self,
        client: &ClientId,
        name: &str,
        was: Presence,
        now: Presence,
        me: &ClientId,
        at_ms: u64,
    ) {
        let online = now != Presence::Offline;
        if client == me || (was != Presence::Offline) == online {
            return;
        }
        let action = if online {
            TrafficAction::CameOnline
        } else {
            TrafficAction::WentOffline
        };
        let client = client.clone();
        self.push(
            TrafficSubject::Member { client, online },
            name,
            action,
            at_ms,
        );
    }

    /// Somebody else was kicked or banned.
    pub fn removed(
        &mut self,
        client: &ClientId,
        name: &str,
        banned: bool,
        me: &ClientId,
        at_ms: u64,
    ) {
        if client == me {
            return;
        }
        let action = if banned {
            TrafficAction::Banned
        } else {
            TrafficAction::Kicked
        };
        let subject = TrafficSubject::Member {
            client: client.clone(),
            online: false,
        };
        self.push(subject, name, action, at_ms);
    }

    /// A server channel was made. DMs are private and are not written.
    pub fn channel_created(&mut self, name: &str, is_dm: bool, at_ms: u64) {
        if !is_dm {
            self.push(TrafficSubject::Channel, name, TrafficAction::Created, at_ms);
        }
    }

    pub fn channel_deleted(&mut self, name: &str, is_dm: bool, at_ms: u64) {
        if !is_dm {
            self.push(TrafficSubject::Channel, name, TrafficAction::Deleted, at_ms);
        }
    }
}
