// Pure DM call ring state machine (incoming rings, outgoing rings, 1-second expiry ticks, and
// missed-call classification).

use std::collections::{BTreeMap, BTreeSet};

use pylon_voice_signal::{
    Snowflake,
    events::{CallRingEnded, ReadyRing},
};

/// Default client-side lifetime for an outgoing "Ringing..." indicator.
pub const OUTGOING_RING_TTL_MS: u64 = 30_000;

/// Interval at which pending incoming and outgoing rings are checked for expiry.
pub const RING_TICK_INTERVAL_MS: u64 = 1_000;

/// Whether a ring end reason represents a missed call for the local user.
pub fn is_missed_ring_reason(reason: &str) -> bool {
    matches!(reason, "expired" | "ended")
}

/// An incoming DM call ring currently pending for this client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingRing {
    pub channel_id: Snowflake,
    pub caller_id: Snowflake,
    /// Deadline in Unix milliseconds.
    pub deadline_ms: u64,
}

/// Details emitted when a pending incoming ring ends or expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingEndedInfo {
    pub channel_id: Snowflake,
    pub caller_id: Snowflake,
    pub deadline_ms: u64,
    pub reason: String,
    pub missed: bool,
}

/// Typed ring notification forwarded to UI hosts via `CallEvent::RingEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingNotification {
    /// A new incoming ring started (or was present in `Ready.rings`).
    Incoming(IncomingRing),
    /// An incoming ring ended (accepted, declined, cancelled, expired, or call ended).
    Ended(RingEndedInfo),
    /// An incoming ring expired or its call ended before being answered.
    Missed(RingEndedInfo),
    /// The set of outgoing recipients currently ringing in a DM call changed.
    OutgoingChanged {
        channel_id: Option<Snowflake>,
        recipients: Vec<Snowflake>,
    },
}

/// Tracks active incoming rings and outgoing rings for the current account session.
#[derive(Debug, Default, Clone)]
pub struct RingTracker {
    incoming: BTreeMap<Snowflake, IncomingRing>,
    outgoing_channel: Option<Snowflake>,
    outgoing: BTreeMap<Snowflake, u64>,
}

impl RingTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn incoming(&self) -> Vec<IncomingRing> {
        self.incoming.values().cloned().collect()
    }

    pub fn outgoing_channel(&self) -> Option<&Snowflake> {
        self.outgoing_channel.as_ref()
    }

    pub fn outgoing_recipients(&self) -> Vec<Snowflake> {
        self.outgoing.keys().cloned().collect()
    }

    pub fn has_active(&self) -> bool {
        !self.incoming.is_empty() || !self.outgoing.is_empty()
    }

    /// Rebuilds the incoming ring map from an authoritative `Ready.rings` list, discarding rings
    /// already past their deadline or belonging to the channel we are already in.
    pub fn apply_ready(
        &mut self,
        ready_rings: &[ReadyRing],
        now_ms: u64,
        self_channel: Option<&Snowflake>,
    ) -> Vec<RingNotification> {
        let mut next = BTreeMap::new();
        let mut notes = Vec::new();
        for raw in ready_rings {
            if raw.deadline <= now_ms || self_channel == Some(&raw.channel_id) {
                continue;
            }
            let ring = IncomingRing {
                channel_id: raw.channel_id.clone(),
                caller_id: raw.caller_id.clone(),
                deadline_ms: raw.deadline,
            };
            if !self.incoming.contains_key(&ring.channel_id) {
                notes.push(RingNotification::Incoming(ring.clone()));
            }
            next.insert(ring.channel_id.clone(), ring);
        }
        // Rings absent from the authoritative Ready ended while no session was attached.
        for (_, ring) in std::mem::replace(&mut self.incoming, next) {
            if self.incoming.contains_key(&ring.channel_id) {
                continue;
            }
            notes.push(RingNotification::Ended(RingEndedInfo {
                channel_id: ring.channel_id,
                caller_id: ring.caller_id,
                deadline_ms: ring.deadline_ms,
                reason: "gone".into(),
                missed: false,
            }));
        }
        notes
    }

    /// Handles a `CallRinging` dispatch. Returns `Some(Incoming)` only when this channel was not
    /// already ringing and the ring is neither expired nor for the channel we are already in.
    pub fn on_ringing(
        &mut self,
        raw: &ReadyRing,
        now_ms: u64,
        self_channel: Option<&Snowflake>,
    ) -> Option<RingNotification> {
        if raw.deadline <= now_ms || self_channel == Some(&raw.channel_id) {
            return None;
        }
        let ring = IncomingRing {
            channel_id: raw.channel_id.clone(),
            caller_id: raw.caller_id.clone(),
            deadline_ms: raw.deadline,
        };
        let is_new = self
            .incoming
            .insert(ring.channel_id.clone(), ring.clone())
            .is_none();
        is_new.then_some(RingNotification::Incoming(ring))
    }

    /// Handles a `CallRingEnded` dispatch (or local decline). Emits `Ended` and, when the reason
    /// is missed (`expired` / `ended`), also emits `Missed`.
    pub fn on_ring_ended(&mut self, ended: &CallRingEnded) -> Vec<RingNotification> {
        let Some(ring) = self.incoming.remove(&ended.channel_id) else {
            return Vec::new();
        };
        let missed = is_missed_ring_reason(&ended.reason);
        let info = RingEndedInfo {
            channel_id: ring.channel_id,
            caller_id: ring.caller_id,
            deadline_ms: ring.deadline_ms,
            reason: ended.reason.clone(),
            missed,
        };
        let mut notes = vec![RingNotification::Ended(info.clone())];
        if missed {
            notes.push(RingNotification::Missed(info));
        }
        notes
    }

    /// Clears any pending incoming ring for `channel_id` when we join it (treated as answered).
    pub fn on_joined_channel(&mut self, channel_id: &Snowflake) -> Vec<RingNotification> {
        let mut notes = Vec::new();
        if let Some(ring) = self.incoming.remove(channel_id) {
            notes.push(RingNotification::Ended(RingEndedInfo {
                channel_id: ring.channel_id,
                caller_id: ring.caller_id,
                deadline_ms: ring.deadline_ms,
                reason: "accepted".into(),
                missed: false,
            }));
        }
        if self.outgoing_channel.as_ref() != Some(channel_id) && !self.outgoing.is_empty() {
            self.outgoing.clear();
            self.outgoing_channel = None;
            notes.push(RingNotification::OutgoingChanged {
                channel_id: None,
                recipients: Vec::new(),
            });
        }
        notes
    }

    /// Records recipients rung by `POST /channels/{id}/call/ring`.
    pub fn start_outgoing(
        &mut self,
        channel_id: Snowflake,
        recipients: &[Snowflake],
        now_ms: u64,
    ) -> Option<RingNotification> {
        if recipients.is_empty() {
            return None;
        }
        if self.outgoing_channel.as_ref() != Some(&channel_id) {
            self.outgoing.clear();
            self.outgoing_channel = Some(channel_id.clone());
        }
        let deadline = now_ms.saturating_add(OUTGOING_RING_TTL_MS);
        for id in recipients {
            self.outgoing.insert(id.clone(), deadline);
        }
        Some(RingNotification::OutgoingChanged {
            channel_id: self.outgoing_channel.clone(),
            recipients: self.outgoing_recipients(),
        })
    }

    /// Drops outgoing ring entries for recipients who joined the call or whose TTL ran out.
    pub fn settle_outgoing(
        &mut self,
        in_call_ids: &BTreeSet<Snowflake>,
        now_ms: u64,
    ) -> Option<RingNotification> {
        if self.outgoing.is_empty() {
            return None;
        }
        let before = self.outgoing.len();
        self.outgoing
            .retain(|id, deadline| !in_call_ids.contains(id) && *deadline > now_ms);
        if self.outgoing.len() == before {
            return None;
        }
        if self.outgoing.is_empty() {
            self.outgoing_channel = None;
        }
        Some(RingNotification::OutgoingChanged {
            channel_id: self.outgoing_channel.clone(),
            recipients: self.outgoing_recipients(),
        })
    }

    /// Periodic 1-second expiry tick: expires overdue incoming rings (emitting `Ended` + `Missed`)
    /// and expires overdue outgoing rings (emitting `OutgoingChanged`).
    pub fn tick_expire(
        &mut self,
        in_call_ids: &BTreeSet<Snowflake>,
        now_ms: u64,
    ) -> Vec<RingNotification> {
        let mut notes = Vec::new();
        let expired_ids: Vec<Snowflake> = self
            .incoming
            .iter()
            .filter(|(_, ring)| ring.deadline_ms <= now_ms)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired_ids {
            if let Some(ring) = self.incoming.remove(&id) {
                let info = RingEndedInfo {
                    channel_id: ring.channel_id,
                    caller_id: ring.caller_id,
                    deadline_ms: ring.deadline_ms,
                    reason: "expired".into(),
                    missed: true,
                };
                notes.push(RingNotification::Ended(info.clone()));
                notes.push(RingNotification::Missed(info));
            }
        }
        if let Some(out_note) = self.settle_outgoing(in_call_ids, now_ms) {
            notes.push(out_note);
        }
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> Snowflake {
        Snowflake::parse(s).unwrap()
    }

    #[test]
    fn incoming_ring_lifecycle_expiry_and_missed_classification() {
        let mut tracker = RingTracker::new();
        let now = 1_700_000_000_000u64;
        let dm = id("500");
        let caller = id("10");

        // Ignored when already in that channel or already expired.
        let expired_ring = ReadyRing {
            channel_id: dm.clone(),
            caller_id: caller.clone(),
            deadline: now,
        };
        assert_eq!(tracker.on_ringing(&expired_ring, now, None), None);
        let active_ring = ReadyRing {
            channel_id: dm.clone(),
            caller_id: caller.clone(),
            deadline: now + 30_000,
        };
        assert_eq!(tracker.on_ringing(&active_ring, now, Some(&dm)), None);

        // Added once; duplicate CallRinging refreshes deadline without re-notifying.
        let note = tracker.on_ringing(&active_ring, now, None).unwrap();
        assert!(matches!(note, RingNotification::Incoming(ref r) if r.channel_id == dm));
        assert_eq!(tracker.on_ringing(&active_ring, now + 1_000, None), None);
        assert!(tracker.has_active());

        // Tick before deadline changes nothing.
        assert!(
            tracker
                .tick_expire(&BTreeSet::new(), now + 29_999)
                .is_empty()
        );

        // Tick at deadline expires the ring and emits both Ended and Missed.
        let expired = tracker.tick_expire(&BTreeSet::new(), now + 30_000);
        assert_eq!(expired.len(), 2);
        assert!(
            matches!(&expired[0], RingNotification::Ended(i) if i.reason == "expired" && i.missed)
        );
        assert!(matches!(&expired[1], RingNotification::Missed(i) if i.channel_id == dm));
        assert!(!tracker.has_active());
    }

    #[test]
    fn declined_ring_is_not_missed_while_ended_ring_is_missed() {
        let mut tracker = RingTracker::new();
        let now = 1_000u64;
        let dm1 = id("501");
        let dm2 = id("502");
        tracker.on_ringing(
            &ReadyRing {
                channel_id: dm1.clone(),
                caller_id: id("10"),
                deadline: now + 30_000,
            },
            now,
            None,
        );
        tracker.on_ringing(
            &ReadyRing {
                channel_id: dm2.clone(),
                caller_id: id("11"),
                deadline: now + 30_000,
            },
            now,
            None,
        );

        let declined = tracker.on_ring_ended(&CallRingEnded {
            channel_id: dm1,
            reason: "declined".into(),
        });
        assert_eq!(declined.len(), 1);
        assert!(matches!(&declined[0], RingNotification::Ended(i) if !i.missed));

        let ended = tracker.on_ring_ended(&CallRingEnded {
            channel_id: dm2,
            reason: "ended".into(),
        });
        assert_eq!(ended.len(), 2);
        assert!(matches!(&ended[1], RingNotification::Missed(i) if i.reason == "ended"));
    }

    #[test]
    fn outgoing_rings_settle_when_recipient_joins_or_ttl_elapses() {
        let mut tracker = RingTracker::new();
        let now = 10_000u64;
        let dm = id("600");
        let u1 = id("21");
        let u2 = id("22");
        let started = tracker.start_outgoing(dm.clone(), &[u1.clone(), u2.clone()], now);
        assert!(matches!(
            started,
            Some(RingNotification::OutgoingChanged { ref recipients, .. }) if recipients.len() == 2
        ));

        // u1 joins the call; only u2 remains ringing.
        let mut in_call = BTreeSet::new();
        in_call.insert(u1);
        let settled = tracker.settle_outgoing(&in_call, now + 5_000);
        assert!(matches!(
            settled,
            Some(RingNotification::OutgoingChanged { ref recipients, .. }) if recipients == &vec![u2.clone()]
        ));

        // u2 expires at TTL.
        let expired = tracker.tick_expire(&in_call, now + OUTGOING_RING_TTL_MS);
        assert_eq!(expired.len(), 1);
        assert!(matches!(
            &expired[0],
            RingNotification::OutgoingChanged { channel_id: None, recipients } if recipients.is_empty()
        ));
        assert!(!tracker.has_active());
    }

    #[test]
    fn a_ring_that_ended_while_the_event_session_was_lost_is_told_to_have_ended() {
        let mut rings = RingTracker::new();
        let ring = ReadyRing {
            channel_id: id("600"),
            caller_id: id("200"),
            deadline: 30_000,
        };
        assert!(matches!(
            rings.on_ringing(&ring, 1_000, None),
            Some(RingNotification::Incoming(_))
        ));
        // Fresh Ready omits the ring because the caller hung up while disconnected.
        let mut told = rings.apply_ready(&[], 5_000, None);
        for second in 6..60 {
            told.extend(rings.tick_expire(&BTreeSet::new(), second * 1_000));
        }
        assert!(
            told.iter().any(|note| matches!(
                note,
                RingNotification::Ended(info)
                    if info.channel_id == id("600") && info.reason == "gone" && !info.missed
            )),
            "expected Ended(reason = \"gone\", missed = false), got {told:?}"
        );
    }
}
