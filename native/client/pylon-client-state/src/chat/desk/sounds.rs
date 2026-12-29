//! Which sound and which banner an event of the chat gets. The sounds of the call itself (joins,
//! leaves, mutes, streams, rings, the link to the server) are decided by the call's model.

use std::collections::BTreeMap;

use pylon_call_api::{
    ChannelId, ClientId, Cue, NotificationRow, NotificationSettings, Presence, SoundState,
};

use super::popups::{Arrival, ArrivalKind, POKE_FRESH_MS};

/// How long it is remembered who left which voice channel: the news that somebody was kicked may
/// come after the news that they left.
pub const LEAVER_MEMORY_MS: u64 = 5_000;

/// Whether a row's sound may play: a row that is off never does, and one that is not pinned not
/// while deafened.
pub fn cue_allowed(cue: Cue, settings: &NotificationSettings, deafened: bool) -> bool {
    match settings.sound_state(NotificationRow::Sound(cue)) {
        SoundState::Off => false,
        SoundState::On => !deafened,
        SoundState::Pinned => true,
    }
}

/// Whether a banner tied to a row shows. An event without a banner switch always does.
pub fn banner_shown(cue: Cue, settings: &NotificationSettings) -> bool {
    settings.banner(NotificationRow::Sound(cue)).unwrap_or(true)
}

/// What the chime of a new message depends on.
#[derive(Debug, Clone, Copy)]
pub struct MessageSound<'a> {
    pub me: &'a ClientId,
    /// Its chat is one that chimes: on screen, or the joined channel's while none is.
    pub live: bool,
    /// It is the text that came with a poll.
    pub poll_comment: bool,
    pub dnd: bool,
    /// The server's time now.
    pub now_ms: u64,
}

/// The sound of a new message. Nothing for our own, for a call's messages, or under Do Not
/// Disturb. A poke sounds wherever it lands, within [`POKE_FRESH_MS`] of its time: a resume
/// replaying an old one stays quiet.
pub fn cue_for_message(arrival: &Arrival<'_>, at: &MessageSound<'_>) -> Option<Cue> {
    if arrival.author == at.me || at.dnd {
        return None;
    }
    match arrival.kind {
        ArrivalKind::CallStarted | ArrivalKind::CallEnded => None,
        ArrivalKind::Poke => arrival
            .timestamp_ms
            .is_some_and(|sent| at.now_ms.abs_diff(sent) <= POKE_FRESH_MS)
            .then_some(Cue::Poked),
        _ => (at.live && !at.poll_comment).then_some(Cue::MessageReceived),
    }
}

/// Whether Do Not Disturb silences a sound: the ones by which somebody else wants us.
pub fn silenced_by_dnd(cue: Cue) -> bool {
    matches!(
        cue,
        Cue::MessageReceived | Cue::Poked | Cue::IncomingCall | Cue::MissedCall
    )
}

/// The server has a message of ours.
pub fn cue_for_sent() -> Cue {
    Cue::MessageSent
}

/// Our own status as the server has it changed, from here or from another device.
pub fn cue_for_own_status(was: Presence, now: Presence) -> Option<Cue> {
    match (was == Presence::Away, now == Presence::Away) {
        (false, true) => Some(Cue::AwayOn),
        (true, false) => Some(Cue::AwayOff),
        _ => None,
    }
}

/// A channel was changed by somebody else: told when it is the one whose call we are in.
pub fn cue_for_channel_edit(edited: &ChannelId, our_voice: Option<&ChannelId>) -> Option<Cue> {
    (our_voice == Some(edited)).then_some(Cue::YourChannelEdited)
}

/// Somebody else was kicked or banned from the server: told when they were in our voice channel.
pub fn cue_for_removal(
    client: &ClientId,
    me: &ClientId,
    banned: bool,
    was_in_our_channel: bool,
) -> Option<Cue> {
    (client != me && was_in_our_channel).then_some(if banned {
        Cue::SomeoneBanned
    } else {
        Cue::SomeoneKickedServer
    })
}

/// We were kicked or banned from the server.
pub fn cue_for_own_removal(banned: bool) -> Cue {
    if banned {
        Cue::YouWereBanned
    } else {
        Cue::YouKickedServer
    }
}

/// The sound of an error banner. A refusal for want of permission has its own: status 403, or a
/// message that says so.
pub fn error_cue(status: Option<u16>, message: &str) -> Cue {
    let message = message.to_ascii_lowercase();
    let permission = status == Some(403)
        || ["permission", "forbidden", "not allowed", "insufficient"]
            .iter()
            .any(|word| message.contains(word));
    if permission {
        Cue::InsufficientPermissions
    } else {
        Cue::Error
    }
}

/// Who lately left which voice channel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentLeavers(BTreeMap<ClientId, (ChannelId, u64)>);

impl RecentLeavers {
    pub fn left(&mut self, client: ClientId, channel: ChannelId, now_ms: u64) {
        self.0
            .retain(|_, (_, at)| now_ms.saturating_sub(*at) <= LEAVER_MEMORY_MS);
        self.0.insert(client, (channel, now_ms));
    }

    /// Whether they left that channel no longer ago than [`LEAVER_MEMORY_MS`].
    pub fn was_in(&self, client: &ClientId, channel: &ChannelId, now_ms: u64) -> bool {
        self.0.get(client).is_some_and(|(left, at)| {
            left == channel && now_ms.saturating_sub(*at) <= LEAVER_MEMORY_MS
        })
    }
}
