use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use pylon_call_api::{
    AccountState, CallPhase, ChangedBy, ClientCommand, ClientId, Cue, EventLink, IncomingRing,
};

/// Grace period after joining, switching, or reconnecting during which stream start/stop cues stay
/// silent so existing channel streams do not chime.
pub const STREAM_BASELINE: Duration = Duration::from_secs(2);

/// Minimum interval between "talking while muted" warnings and cues (reset on each new mute).
pub const TALKING_WHILE_MUTED_COOLDOWN: Duration = Duration::from_secs(10);

/// A newly arriving incoming ring plays its chime only when more than this much time remains.
pub const INCOMING_RING_MIN_REMAINING_MS: u64 = 5_000;

/// Returns whether a cue stays audible while deafened.
pub fn is_pinned_cue(cue: Cue) -> bool {
    matches!(
        cue,
        Cue::MicMuted | Cue::MicUnmuted | Cue::SoundMuted | Cue::SoundUnmuted
    )
}

/// Decides whether `cue` may play under the current sound setting and deafen state.
pub fn should_play_cue(cue: Cue, sounds_on: bool, deafened: bool) -> bool {
    if !sounds_on {
        return false;
    }
    if deafened && !is_pinned_cue(cue) {
        return false;
    }
    true
}

/// Pushes `ClientCommand::PlayCue(cue)` if permitted by the cue policy.
pub fn maybe_push_cue(
    commands: &mut Vec<ClientCommand>,
    cue: Cue,
    sounds_on: bool,
    deafened: bool,
) -> bool {
    if should_play_cue(cue, sounds_on, deafened) {
        commands.push(ClientCommand::PlayCue(cue));
        true
    } else {
        false
    }
}

/// Cue for our own channel transition (`ChannelChanged`).
pub fn cue_for_channel_change(
    to: Option<&pylon_call_api::ChannelId>,
    by: ChangedBy,
) -> Option<Cue> {
    match (by, to) {
        (ChangedBy::Recovery, _) => None,
        (ChangedBy::Us, Some(_)) => Some(Cue::ChannelSwitched),
        (ChangedBy::Us, None) => None,
        (ChangedBy::Moderator, Some(_)) => Some(Cue::ChannelSwitched),
        (ChangedBy::Moderator, None) => Some(Cue::TakenOut),
    }
}

/// Cues for account state and event-socket link transitions.
///
/// When a voice call is currently reconnecting, the `Connected` cue waits for the call itself to
/// settle back to `CallPhase::Connected`.
pub fn cue_for_account_transition(
    prev: &AccountState,
    next: &AccountState,
    call_phase: &CallPhase,
) -> Option<Cue> {
    match (prev, next) {
        // Signed in to a live session.
        (
            AccountState::SignedOut(_) | AccountState::SigningIn,
            AccountState::Online {
                link: EventLink::Connected,
                ..
            },
        ) => Some(Cue::Connected),
        // Signed out from an active session.
        (AccountState::Online { .. }, AccountState::SignedOut(_)) => Some(Cue::Disconnected),
        // Event socket lost.
        (
            AccountState::Online {
                link: EventLink::Connected,
                ..
            },
            AccountState::Online {
                link: EventLink::Reconnecting { .. } | EventLink::Offline,
                ..
            },
        ) => Some(Cue::ConnectionLost),
        // Event socket came back after an outage.
        (
            AccountState::Online {
                link: EventLink::Reconnecting { .. } | EventLink::Offline,
                ..
            },
            AccountState::Online {
                link: EventLink::Connected,
                ..
            },
        ) => {
            if matches!(call_phase, CallPhase::Reconnecting { .. }) {
                None
            } else {
                Some(Cue::Connected)
            }
        }
        _ => None,
    }
}

/// Cue for a call phase transition: `Connected` plays only when recovering from a real outage.
pub fn cue_for_call_phase_transition(prev: &CallPhase, next: &CallPhase) -> Option<Cue> {
    match (prev, next) {
        (CallPhase::Reconnecting { .. }, CallPhase::Connected { .. }) => Some(Cue::Connected),
        _ => None,
    }
}

/// Cue when our server-mute (gag) state changes.
pub fn cue_for_gag_change(prev_gagged: bool, next_gagged: bool) -> Option<Cue> {
    if prev_gagged == next_gagged {
        None
    } else if next_gagged {
        Some(Cue::Gagged)
    } else {
        Some(Cue::Ungagged)
    }
}

/// Cues for peers entering or leaving our current voice channel.
pub fn cues_for_channel_members(
    prev_members: &BTreeSet<ClientId>,
    next_members: &BTreeSet<ClientId>,
) -> Vec<Cue> {
    let mut cues = Vec::new();
    if next_members.iter().any(|id| !prev_members.contains(id)) {
        cues.push(Cue::SomeoneJoined);
    }
    if prev_members.iter().any(|id| !next_members.contains(id)) {
        cues.push(Cue::SomeoneLeft);
    }
    cues
}

/// Returns whether a newly received incoming ring should play `Cue::IncomingCall`.
pub fn should_chime_incoming_ring(ring: &IncomingRing, now_unix_ms: Option<u64>) -> bool {
    match now_unix_ms {
        Some(now_ms) => {
            ring.deadline_unix_ms.saturating_sub(now_ms) > INCOMING_RING_MIN_REMAINING_MS
        }
        None => ring.deadline_unix_ms > INCOMING_RING_MIN_REMAINING_MS,
    }
}

/// Returns whether stream start/stop cues are suppressed by the post-join/reconnect baseline.
pub fn in_stream_baseline(baseline_until: Option<Instant>, now: Instant) -> bool {
    baseline_until.is_some_and(|until| now < until)
}
