// The deadlines the session's loop waits for, and which of them the session can act on in its
// phase. One table decides both what the loop is offered and what a turn acts on when it fires:
// a deadline the session could not act on in its phase is not offered, since the loop would wake
// for it again at once, for ever, reading no socket meanwhile.
//
// What is still offered and fires without being acted on (a deadline that stays where it was
// after its turn) is said once as an error and not offered again at that instant: a mistake
// costs that one deadline, never the loop.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

/// What a deadline of the session's loop is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timer {
    /// The outage has lasted too long: the stay ends.
    GiveUp,
    /// Backend reported `channel_id: null`; waiting briefly for a voice close code before ending.
    TakenOut,
    /// A request the node has left unanswered for the matcher's timeout.
    Request,
    /// A resume or a new session not taken up in time.
    Handshake,
    /// No ticket for a new session in time.
    Ticket,
    /// The next attempt at the session: a resume, or op 14 for a new one.
    Attempt,
    /// A transport not connected within its limit.
    Paths,
    /// The devices: a stream to open again, their figures each second.
    Devices,
    /// The call's member: its timers.
    Call,
    /// A sink whose CreateSink or ConfigureSink failed, to make again.
    SinkRetry,
    /// The microphone's speaking flags change on their own (a tone's beeps).
    Speaking,
    /// Periodic 1-second tick expiring overdue incoming and outgoing DM call rings.
    RingExpiry,
    /// Stream attenuation release hold timer (800 ms hold before 350 ms release ramp).
    Attenuation,
    /// Our share: its lease, its capture, its engine and its path each have a limit.
    Share,
    /// Our camera: the same without a lease.
    Camera,
    /// The lists an interface picks from, and the look for a followed window.
    Lists,
    /// The uplink divided again, and what we send reported, while we send video.
    Uplink,
    /// Periodic 1-second emission of connection quality stats (RTT and packet loss).
    Quality,
}

/// What acting on a deadline needs of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    /// A socket carries the session: what it does goes out on it.
    Attached,
    /// A socket carries the session, and the session is ready: it makes what only a ready session
    /// can.
    AttachedReady,
}

impl Timer {
    /// Every timer, in the order a turn acts on those that are due: what ends the stay or the
    /// session first.
    pub const ALL: [Timer; 18] = [
        Timer::GiveUp,
        Timer::TakenOut,
        Timer::Request,
        Timer::Handshake,
        Timer::Ticket,
        Timer::Attempt,
        Timer::Paths,
        Timer::Devices,
        Timer::Call,
        Timer::SinkRetry,
        Timer::Speaking,
        Timer::RingExpiry,
        Timer::Attenuation,
        Timer::Share,
        Timer::Camera,
        Timer::Lists,
        Timer::Uplink,
        Timer::Quality,
    ];

    fn index(self) -> usize {
        self as usize
    }

    /// What acting on this deadline needs. A sink made again while no socket carries the session
    /// would be refused by the matcher and lost with its budget; the speaking flags go out on the
    /// socket, and a resume sends them anew. Everything else is acted on in any phase: what our share
    /// and our camera cannot send then they keep until a socket carries the session.
    pub fn needs(self) -> Needs {
        match self {
            Timer::SinkRetry => Needs::AttachedReady,
            Timer::Speaking => Needs::Attached,
            Timer::GiveUp
            | Timer::TakenOut
            | Timer::Request
            | Timer::Handshake
            | Timer::Ticket
            | Timer::Attempt
            | Timer::Paths
            | Timer::Devices
            | Timer::Call
            | Timer::RingExpiry
            | Timer::Attenuation
            | Timer::Share
            | Timer::Camera
            | Timer::Lists
            | Timer::Uplink
            | Timer::Quality => Needs::Nothing,
        }
    }
}

/// Where the session stands, as far as acting on its deadlines goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phase {
    /// A socket carries the session: there is one, and the session is not waiting on a resume.
    pub attached: bool,
    /// The session's first Channel snapshot has come.
    pub ready: bool,
}

impl Phase {
    #[cfg(test)]
    pub const ALL: [Phase; 4] = [
        Phase {
            attached: false,
            ready: false,
        },
        Phase {
            attached: false,
            ready: true,
        },
        Phase {
            attached: true,
            ready: false,
        },
        Phase {
            attached: true,
            ready: true,
        },
    ];

    /// Whether the session can act on `timer` now.
    pub fn can(self, timer: Timer) -> bool {
        match timer.needs() {
            Needs::Nothing => true,
            Needs::Attached => self.attached,
            Needs::AttachedReady => self.attached && self.ready,
        }
    }
}

/// When the figures printed every `interval` are next due, the report due at `due` having been
/// made at `now`. Behind by a whole interval or more (the loop was stalled), the next report is a
/// full interval from now: counting on from `due` would make the missed ones one after another.
pub fn next_report(due: Instant, now: Instant, interval: Duration) -> Instant {
    let next = due + interval;
    if next > now { next } else { now + interval }
}

/// When each timer next falls due, if it is pending.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pending([Option<Instant>; Timer::ALL.len()]);

impl Pending {
    pub fn set(&mut self, timer: Timer, at: Option<Instant>) {
        self.0[timer.index()] = at;
    }

    pub fn get(&self, timer: Timer) -> Option<Instant> {
        self.0[timer.index()]
    }
}

/// The deadlines that fired and were not acted on, kept from being offered again.
#[derive(Debug, Default)]
pub struct Timers {
    stuck: HashMap<Timer, Instant>,
    told: HashSet<Timer>,
}

impl Timers {
    /// The deadlines offered to the loop in `phase`: every pending one the session can act on,
    /// but one that fired at that instant and was not acted on.
    pub fn offered(&self, pending: &Pending, phase: Phase) -> Vec<(Timer, Instant)> {
        Timer::ALL
            .into_iter()
            .filter(|timer| phase.can(*timer))
            .filter_map(|timer| pending.get(timer).map(|at| (timer, at)))
            .filter(|(timer, at)| self.stuck.get(timer) != Some(at))
            .collect()
    }

    /// The deadline the loop waits for.
    pub fn next(&self, pending: &Pending, phase: Phase) -> Option<Instant> {
        self.offered(pending, phase)
            .into_iter()
            .map(|(_, at)| at)
            .min()
    }

    /// The offered deadlines due at `now`, in the order to act on them.
    pub fn due(&self, pending: &Pending, phase: Phase, now: Instant) -> Vec<(Timer, Instant)> {
        self.offered(pending, phase)
            .into_iter()
            .filter(|(_, at)| *at <= now)
            .collect()
    }

    /// After a turn acted on `acted`, with `pending` and `phase` as the turn left them: a
    /// deadline still offered at the instant it was acted on was not consumed. It is not offered
    /// again at that instant. Returns those to tell of, each kind once.
    pub fn after(
        &mut self,
        acted: &[(Timer, Instant)],
        pending: &Pending,
        phase: Phase,
    ) -> Vec<Timer> {
        // A deadline that moved on is offered again.
        self.stuck
            .retain(|timer, at| pending.get(*timer) == Some(*at));
        let mut tell = Vec::new();
        for (timer, at) in acted {
            if phase.can(*timer) && pending.get(*timer) == Some(*at) {
                self.stuck.insert(*timer, *at);
                if self.told.insert(*timer) {
                    tell.push(*timer);
                }
            }
        }
        tell
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Every kind of deadline pending, each at its own instant before `now`.
    fn everything(now: Instant) -> Pending {
        let mut pending = Pending::default();
        for (n, timer) in Timer::ALL.into_iter().enumerate() {
            pending.set(timer, Some(now - Duration::from_millis(100 - n as u64)));
        }
        pending
    }

    #[test]
    fn every_deadline_offered_in_a_phase_is_one_the_phase_can_act_on_and_is_due_when_it_fires() {
        let now = Instant::now() + Duration::from_secs(1);
        let timers = Timers::default();
        for phase in Phase::ALL {
            // Each kind alone, then all at once.
            for timer in Timer::ALL {
                let mut pending = Pending::default();
                let at = now - Duration::from_millis(5);
                pending.set(timer, Some(at));
                let offered = timers.next(&pending, phase);
                let due = timers.due(&pending, phase, now);
                if phase.can(timer) {
                    assert_eq!(offered, Some(at), "{timer:?} in {phase:?}");
                    assert_eq!(due, vec![(timer, at)], "{timer:?} in {phase:?}");
                } else {
                    assert_eq!(offered, None, "{timer:?} offered in {phase:?}");
                    assert!(due.is_empty(), "{timer:?} due in {phase:?}");
                }
            }
            let pending = everything(now);
            let due = timers.due(&pending, phase, now);
            assert!(due.iter().all(|(timer, _)| phase.can(*timer)), "{phase:?}");
            let offered = timers.next(&pending, phase).unwrap();
            assert!(due.iter().any(|(_, at)| *at == offered), "{phase:?}");
        }
    }

    #[test]
    fn a_report_made_late_is_followed_by_one_a_full_interval_later_not_at_once() {
        let interval = Duration::from_secs(1);
        let t0 = Instant::now();
        // On time, or a little late: the grid goes on.
        assert_eq!(next_report(t0, t0, interval), t0 + interval);
        assert_eq!(
            next_report(t0, t0 + Duration::from_millis(300), interval),
            t0 + interval
        );
        // Stalled for seconds: the next is an interval from now, not already due.
        let now = t0 + Duration::from_secs(5);
        assert_eq!(next_report(t0, now, interval), now + interval);
        assert!(next_report(t0, t0 + interval, interval) > t0 + interval);
    }

    #[test]
    fn a_sink_retry_waits_while_no_socket_carries_a_ready_session() {
        let now = Instant::now();
        let mut pending = Pending::default();
        pending.set(Timer::SinkRetry, Some(now));
        let timers = Timers::default();
        // Detached (the socket dropped, a resume waits), or attached but not ready yet: not
        // offered, so the loop goes on reading its sockets.
        for phase in [
            Phase {
                attached: false,
                ready: true,
            },
            Phase {
                attached: false,
                ready: false,
            },
            Phase {
                attached: true,
                ready: false,
            },
        ] {
            assert_eq!(timers.next(&pending, phase), None, "{phase:?}");
        }
        // Taken up once the resume is done.
        let resumed = Phase {
            attached: true,
            ready: true,
        };
        assert_eq!(timers.next(&pending, resumed), Some(now));
    }

    #[test]
    fn a_deadline_that_fires_and_stays_where_it_was_is_told_once_and_not_offered_again() {
        let now = Instant::now();
        let phase = Phase {
            attached: true,
            ready: true,
        };
        let mut timers = Timers::default();
        let mut pending = Pending::default();
        pending.set(Timer::Call, Some(now));
        pending.set(Timer::Devices, Some(now + Duration::from_secs(1)));
        let acted = timers.due(&pending, phase, now);
        assert_eq!(acted, vec![(Timer::Call, now)]);
        // The turn left it where it was.
        assert_eq!(timers.after(&acted, &pending, phase), vec![Timer::Call]);
        assert_eq!(
            timers.next(&pending, phase),
            Some(now + Duration::from_secs(1)),
            "the loop waits for the next one, not this one again"
        );
        assert!(timers.due(&pending, phase, now).is_empty());
        // It moves on: offered again; stuck again later, it is not told twice.
        pending.set(Timer::Call, Some(now + Duration::from_millis(500)));
        timers.after(&[], &pending, phase);
        assert_eq!(
            timers.next(&pending, phase),
            Some(now + Duration::from_millis(500))
        );
        let acted = vec![(Timer::Call, now + Duration::from_millis(500))];
        assert!(timers.after(&acted, &pending, phase).is_empty());
        assert_eq!(
            timers.next(&pending, phase),
            Some(now + Duration::from_secs(1))
        );
        // One that a turn consumed is no concern.
        let mut timers = Timers::default();
        let mut moved = Pending::default();
        moved.set(Timer::Devices, Some(now + Duration::from_secs(1)));
        assert!(
            timers
                .after(&[(Timer::Devices, now)], &moved, phase)
                .is_empty()
        );
    }
}
