//! Who is typing, and the throttle on telling a channel that we are. Times are Unix milliseconds
//! by this machine's clock.

use std::collections::BTreeMap;

use pylon_chat_api::{ChannelId, ClientId};

/// How long somebody's notice stands, and how often ours is sent to one channel at most.
pub const TYPING_MS: u64 = 10_000;

/// One client's notice.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    client: ClientId,
    channel: ChannelId,
    expires_at_ms: u64,
}

/// The notices standing and when ours last went to each channel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Typing {
    /// In the order the latest notices came.
    entries: Vec<Entry>,
    sent: BTreeMap<ChannelId, u64>,
}

impl Typing {
    /// We typed in a channel. `true`: tell it now.
    pub fn notice(&mut self, channel: &ChannelId, now_ms: u64) -> bool {
        let recent = self
            .sent
            .get(channel)
            .and_then(|sent| now_ms.checked_sub(*sent))
            .is_some_and(|since| since < TYPING_MS);
        if !recent {
            self.sent.insert(channel.clone(), now_ms);
        }
        !recent
    }

    /// Somebody is typing. It replaces what was held of them, in whatever channel.
    pub fn started(&mut self, channel: ChannelId, client: ClientId, at_ms: u64) {
        self.stopped(&client);
        self.entries.push(Entry {
            client,
            channel,
            expires_at_ms: at_ms.saturating_add(TYPING_MS),
        });
    }

    /// Somebody's notice ends: their message is here.
    pub fn stopped(&mut self, client: &ClientId) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| &e.client != client);
        self.entries.len() != before
    }

    /// Drops the notices that have run out. `true`: some did.
    pub fn expire(&mut self, now_ms: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.expires_at_ms > now_ms);
        self.entries.len() != before
    }

    /// When the next notice runs out, for whoever wakes [`Typing::expire`].
    pub fn next_expiry(&self) -> Option<u64> {
        self.entries.iter().map(|e| e.expires_at_ms).min()
    }

    /// Who else is typing in a channel.
    pub fn typing_in(&self, channel: &ChannelId, me: Option<&ClientId>) -> Vec<ClientId> {
        self.entries
            .iter()
            .filter(|e| &e.channel == channel && me != Some(&e.client))
            .map(|e| e.client.clone())
            .collect()
    }

    pub(super) fn forget(&mut self, channel: &ChannelId) {
        self.entries.retain(|e| &e.channel != channel);
        self.sent.remove(channel);
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// The indicator's words for the names of those typing, `None` for nobody. The caller leaves out
/// whoever it cannot name.
pub fn typing_line<S: AsRef<str>>(names: &[S]) -> Option<String> {
    Some(match names {
        [] => return None,
        [a] => format!("{} is typing", a.as_ref()),
        [a, b] => format!("{} and {} are typing", a.as_ref(), b.as_ref()),
        [a, b, c] => format!(
            "{}, {} and {} are typing",
            a.as_ref(),
            b.as_ref(),
            c.as_ref()
        ),
        _ => "Several people are typing".to_owned(),
    })
}
