// What a voice client does when its session's socket goes, and when to try again. No I/O and no
// clock of its own: callers pass the time in, and the jitter.
//
// The voice node (crates/pylon-voice/src/signal.rs) holds a ready session whose socket dropped
// without a close for RESUME_GRACE (20 s). Within that hold a Resume on a new socket picks the
// session up: the node rotates the resume token, answers Resumed, and replays every update after
// the client's `last_seq` from a window of its last 1024 (pylon-sfu session/outbox.rs); a
// `last_seq` outside the window gets Resumed and then 4003. A Resume for a session it no longer
// holds, or with a stale token, is closed with 4003. Every close the node sends with a code ends
// the session (close.rs). The media transports are untouched while the session is held: the node
// pauses the session (speaking cleared, the call's group stops waiting on it), not its media.
//
// Once a session is gone, a new one needs a new ticket (op 14 on the event socket; tickets live
// 30 s), then Identify. The backend takes a client out of voice 45 s after its media session ended
// (services/voice/control.rs, `connect_grace`), so 65 s after a drop the node did not see resumed.
//
// The schedule is the Electron client's (soup/index.js `reconnectDelay`): 1 s doubling, jittered
// to 50..100 %, capped, and given up 40 s after the drop. Its cap is 30 s throughout, which with a
// 20 s hold leaves most outages that end between 11 and 20 s resumed only after the hold ran out,
// and pushes a sixth attempt (15 to 30 s after a fifth at 15.5 to 31 s) past the give-up. Here
// the cap is 4 s for a Resume, which has to land inside the node's hold, and 30 s for a fresh
// session, which gains nothing from being tried sooner; no attempt is scheduled
// after the give-up deadline (the last one is pulled in before it); and once the hold has run out
// a Resume is no longer tried, since it can only be refused.

use std::time::{Duration, Instant};

use crate::{
    Socket,
    close::{CloseAction, classify_close},
    frame::{EventCursor, Frame},
    ids::Snowflake,
    matcher::{RequestMatcher, Settled, Ticket, VoiceProtocolError},
    message::{Request, ServerMessage},
};

/// The first delay before a new attempt.
pub const BASE_DELAY: Duration = Duration::from_secs(1);

/// The longest delay before a Resume: it has to land inside the node's hold of the session, and an
/// attempt costs the node one socket, never the backend.
pub const HELD_MAX_DELAY: Duration = Duration::from_secs(4);

/// The longest delay before a fresh session, as the Electron client caps every delay.
pub const MAX_DELAY: Duration = Duration::from_secs(30);

/// How long the node holds a session whose socket dropped (pylon-voice signal.rs, RESUME_GRACE).
pub const NODE_RESUME_GRACE: Duration = Duration::from_secs(20);

/// How much later than our own count the node's hold may run out. The node starts it when its
/// read of the socket fails, which for a cut connection is when ours fails too, give or take the
/// delivery of the FIN or RST and the scheduling of both sides; 2 s covers that many times over.
/// A hold that started later still (a half-open socket the node noticed late) is resumed only
/// within this window: a later one costs a leave and rejoin where a Resume might still have worked.
pub const HOLD_MARGIN: Duration = Duration::from_secs(2);

/// After this long from the drop the session is taken as gone, and a new one is made in its
/// place: a Resume could only be refused.
pub const HELD_FOR: Duration =
    Duration::from_secs(NODE_RESUME_GRACE.as_secs() + HOLD_MARGIN.as_secs());

/// How long after the drop recovery is given up and the client leaves voice. The Electron
/// client's VOICE_GIVE_UP_MS: below the backend's reap of a member without a media session (65 s
/// after a drop the node did not see resumed), so the client's own leave comes first and says why.
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(40);

/// No attempt is begun later than this before the give-up: one begun after would be cut short.
pub const LAST_ATTEMPT_BEFORE_GIVE_UP: Duration = Duration::from_secs(1);

/// How long a resume may take from the socket's open to the Done behind the replay.
pub const RESUME_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a new session may take from the socket's open to ready. The node waits up to 5 s for
/// a ticket the backend has not pushed to it yet before it answers Identify.
pub const ESTABLISH_TIMEOUT: Duration = Duration::from_secs(20);

/// Attempts at a first session before the join is given up.
pub const INITIAL_ATTEMPTS: u32 = 3;

/// The waits before each new attempt at a sink whose CreateSink or ConfigureSink failed, as the
/// Electron client retries a microphone's sink (voiceRecoveryState.js). After the last the source
/// goes without a sink until a new snapshot lists it.
pub const SINK_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(750),
    Duration::from_millis(2000),
];

/// The wait before retry number `attempt` (from 0) of a sink, or `None` once its budget is spent.
pub fn sink_retry_delay(attempt: u32) -> Option<Duration> {
    SINK_RETRY_DELAYS.get(attempt as usize).copied()
}

/// The delay before attempt `attempt` (from 0), capped at `cap`, with `jitter` in 0..1 taking it
/// to 50..100 % of the uncapped figure: many clients dropped at once (a node restart) do not come
/// back at once.
pub fn backoff_delay(attempt: u32, cap: Duration, jitter: f64) -> Duration {
    let doubled = BASE_DELAY
        .checked_mul(1u32.checked_shl(attempt.min(31)).unwrap_or(u32::MAX))
        .unwrap_or(cap);
    let jitter = if jitter.is_finite() {
        jitter.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ms = doubled.min(cap).as_secs_f64() * 1000.0 * (0.5 + jitter * 0.5);
    Duration::from_millis(ms.round() as u64)
}

/// Why the session's socket went, or why it can't be used any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loss {
    /// The socket closed: with the node's code, or without one (a dropped connection).
    Closed(Option<u16>),
    /// Nothing came on the socket, not even the node's pings, for the liveness limit.
    Silent,
    /// A new socket could not be opened or set up (connect, TLS, upgrade, or a timeout before the
    /// session was taken up).
    Unreachable,
    /// A request went unanswered for the matcher's timeout. `again`: the same request timed out
    /// before, and a resume since did not help.
    RequestTimeout { again: bool },
    /// The stream can't be trusted: an answer nothing waited for, an unreadable frame, a frame
    /// out of the handshake's order, or a refusal no request claims on the session.
    Untrusted,
    /// The session itself is broken on our side: a media path dead, a transport refused, the
    /// receiving or microphone session closed under us.
    Broken,
}

/// What to do about a loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Keep the session, its transports and media, and Resume it on a new socket.
    Resume,
    /// The session is over: tear its media down and make a new one (a new ticket, Identify).
    Fresh,
    /// Don't come back. `leave`: whether to send op 5 out of voice; not after another device took
    /// voice over (that would take it out of voice) or after a kick (the backend did already).
    Stop { leave: bool },
    /// This client can no longer speak to the node.
    Update,
}

/// What `loss` calls for. `resumable`: the node holds the session for a resume (it was ready and
/// we have its Session), and the hold has not run out.
pub fn plan(loss: &Loss, resumable: bool) -> Plan {
    let resume = if resumable { Plan::Resume } else { Plan::Fresh };
    match loss {
        Loss::Closed(code) => match classify_close(Socket::Voice, *code).action {
            CloseAction::Resume => resume,
            // A new session; if the backend has us out of voice, the ticket request says so.
            CloseAction::Fresh | CloseAction::IfInVoice | CloseAction::Reauth => Plan::Fresh,
            CloseAction::Stop => Plan::Stop { leave: false },
            CloseAction::Update => Plan::Update,
        },
        Loss::Silent | Loss::Unreachable | Loss::RequestTimeout { again: false } => resume,
        Loss::RequestTimeout { again: true } | Loss::Untrusted | Loss::Broken => Plan::Fresh,
    }
}

/// The kind of attempt to make next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempt {
    Resume,
    Fresh,
}

/// When to make the next attempt, or that recovery is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Make an attempt of this kind at this time.
    At(Instant, Attempt),
    /// Give up: the deadline passed, or a first join used up its attempts.
    GiveUp,
}

/// The attempts of one outage: how many, since when, and when it is given up. The outage begins
/// when the session's socket is lost or one of its media paths is found dead, and lasts until the
/// caller says it is over (`recovered`): a session ready on a socket, with media that flows.
/// Sessions made along the way do not end it.
#[derive(Debug, Clone, Default)]
pub struct Recovery {
    /// Attempts scheduled since the last success; a resume's delay grows with it.
    attempts: u32,
    /// Those of them at a new session; its delay grows with these alone. The resumes that came
    /// before say nothing about a new session: when the node's hold runs out it is tried from the
    /// first delay, not from the one the failed resumes grew to.
    fresh_attempts: u32,
    /// When the outage began, while there is one: the give-up counts from it.
    since: Option<Instant>,
    /// When the session's socket was lost, until a socket carries a session again: the node's
    /// hold of the session counts from it.
    held_from: Option<Instant>,
    /// A session has been ready once: before that only `INITIAL_ATTEMPTS` are made.
    ever_ready: bool,
    give_up_after: Option<Duration>,
}

impl Recovery {
    pub fn new() -> Self {
        Self::default()
    }

    /// With another give-up delay than `GIVE_UP_AFTER` (tests).
    pub fn with_give_up(give_up_after: Duration) -> Self {
        Self {
            give_up_after: Some(give_up_after),
            ..Self::default()
        }
    }

    fn give_up_after(&self) -> Duration {
        self.give_up_after.unwrap_or(GIVE_UP_AFTER)
    }

    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn ever_ready(&self) -> bool {
        self.ever_ready
    }

    /// When the outage began, while recovering.
    pub fn since(&self) -> Option<Instant> {
        self.since
    }

    /// The socket was lost at `now`. The outage's clock starts at the first loss and runs through
    /// every failed attempt until a success.
    pub fn lost(&mut self, now: Instant) {
        self.since.get_or_insert(now);
        self.held_from.get_or_insert(now);
    }

    /// A media path was found dead at `at` while the socket still carries the session: the
    /// outage's clock starts, the node's hold does not.
    pub fn impaired(&mut self, at: Instant) {
        self.since.get_or_insert(at);
    }

    /// A socket carries a session again (a resume worked, or a new session is ready) while the
    /// outage may go on for want of media: a later loss of the socket starts the node's hold anew.
    pub fn attached(&mut self) {
        self.held_from = None;
    }

    /// Whether the node may still hold the session at `now`.
    pub fn held_at(&self, now: Instant) -> bool {
        self.held_from
            .is_none_or(|held| now.saturating_duration_since(held) < HELD_FOR)
    }

    /// When recovery is given up, while recovering after a ready session.
    pub fn give_up_at(&self) -> Option<Instant> {
        self.since
            .filter(|_| self.ever_ready)
            .map(|since| since + self.give_up_after())
    }

    /// The next attempt after a loss planned as `plan` at `now`. A Resume that the hold no longer
    /// covers becomes a fresh session. `immediate`: no wait (a Resume the node refused: the new
    /// session follows at once). `jitter` in 0..1.
    pub fn schedule(&mut self, now: Instant, plan: Attempt, immediate: bool, jitter: f64) -> Next {
        self.lost(now);
        if !self.ever_ready && self.attempts + 1 >= INITIAL_ATTEMPTS {
            return Next::GiveUp;
        }
        let held = self.held_at(now);
        let kind = match plan {
            Attempt::Resume if held => Attempt::Resume,
            _ => Attempt::Fresh,
        };
        // Only a Resume has to land inside the hold; a fresh session gains nothing from being
        // tried sooner than the backoff says.
        let cap = if kind == Attempt::Resume {
            HELD_MAX_DELAY
        } else {
            MAX_DELAY
        };
        let earlier = match kind {
            Attempt::Resume => self.attempts,
            Attempt::Fresh => self.fresh_attempts,
        };
        let delay = if immediate {
            Duration::ZERO
        } else {
            backoff_delay(earlier, cap, jitter)
        };
        self.attempts += 1;
        if kind == Attempt::Fresh {
            self.fresh_attempts += 1;
        }
        let mut at = now + delay;
        // A Resume planned past the hold is pointless: it waits no longer than the hold.
        if kind == Attempt::Resume
            && let Some(held) = self.held_from
        {
            at = at.min(held + HELD_FOR);
        }
        if let Some(give_up) = self.give_up_at() {
            let last = give_up
                .checked_sub(LAST_ATTEMPT_BEFORE_GIVE_UP)
                .unwrap_or(give_up);
            if now >= last {
                return Next::GiveUp;
            }
            at = at.min(last);
        }
        Next::At(at, kind)
    }

    /// Whether an attempt due at `now` should still be a Resume: the hold may have run out while
    /// it waited.
    pub fn attempt_kind(&self, now: Instant, planned: Attempt) -> Attempt {
        match planned {
            Attempt::Resume if self.held_at(now) => Attempt::Resume,
            _ => Attempt::Fresh,
        }
    }

    /// The outage is over: a session is ready on a socket and its media flows. The next outage
    /// starts from the first delay.
    pub fn recovered(&mut self) {
        self.attempts = 0;
        self.fresh_attempts = 0;
        self.since = None;
        self.held_from = None;
        self.ever_ready = true;
    }
}

/// What a session's own socket frames mean, beside what the matcher pairs: the handshake.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// The node started the session: its id. The resume token is kept, never shown.
    Started(Snowflake),
    /// The node took the session up again on this socket; the replay follows. The matcher has
    /// sent the Sync behind it: its Done ends the resume (`Resumable::settled`).
    Resumed,
    /// Seen before (the replay overlapping what came before the drop): skip it.
    Duplicate,
    /// For the matcher, then the caller.
    Message,
}

/// Where a session stands with its sockets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Identify sent on the first socket, or not yet.
    Identifying,
    /// A socket carries the session.
    Attached,
    /// No socket: the session waits on the node for a resume.
    Detached,
    /// Resume sent on a new socket, Resumed not yet in.
    Resuming,
    /// Resumed in; the replay comes, then the Done of this Sync.
    Replaying(Ticket),
}

/// One session's identity on the node and its place in the event stream, kept across its
/// sockets: what a Resume needs, and the checks on a socket's first frames.
pub struct Resumable {
    id: Option<Snowflake>,
    /// The current resume token. Rotated by every Resumed, never printed.
    token: Option<String>,
    cursor: EventCursor,
    phase: Phase,
    /// A request that timed out once, so a second time after a resume ends the session.
    timed_out: Option<TimedOut>,
}

/// A request that went unanswered, kept until a resume has completed and a request of its name
/// has settled since: then the resume helped, and a later timeout of that name is a first again.
#[derive(Debug, Clone, Copy)]
struct TimedOut {
    request: &'static str,
    resumed: bool,
    settled: bool,
}

impl std::fmt::Debug for Resumable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resumable")
            .field("id", &self.id)
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .field("last_seq", &self.cursor.last_seq())
            .field("phase", &self.phase)
            .finish()
    }
}

impl Default for Resumable {
    fn default() -> Self {
        Self::new()
    }
}

impl Resumable {
    pub fn new() -> Self {
        Self {
            id: None,
            token: None,
            cursor: EventCursor::default(),
            phase: Phase::Identifying,
            timed_out: None,
        }
    }

    /// The node's id for the session, once it sent one.
    pub fn id(&self) -> Option<&Snowflake> {
        self.id.as_ref()
    }

    /// The highest seq applied: what a Resume sends.
    pub fn last_seq(&self) -> u64 {
        self.cursor.last_seq()
    }

    /// The node has the session's id and token, so it can be resumed.
    pub fn can_resume(&self) -> bool {
        self.id.is_some() && self.token.is_some()
    }

    /// No socket carries the session: it waits on the node, its requests parked in `matcher`.
    pub fn is_detached(&self) -> bool {
        matches!(
            self.phase,
            Phase::Detached | Phase::Resuming | Phase::Replaying(_)
        )
    }

    /// A Resume is under way: sent, or answered and replaying.
    pub fn is_resuming(&self) -> bool {
        matches!(self.phase, Phase::Resuming | Phase::Replaying(_))
    }

    /// The session's socket is gone and the session waits for a resume: the matcher parks what
    /// is in flight. A socket lost in the middle of a resume leaves the session detached for the
    /// next one.
    pub fn detach(&mut self, matcher: &mut RequestMatcher, reason: &str) {
        matcher.detach(reason);
        self.phase = Phase::Detached;
    }

    /// A new socket is open for the detached session: the Resume to send first. `None` when the
    /// session can't be resumed (the node never sent its Session).
    pub fn resume_request(&mut self) -> Option<Request> {
        let (Some(session), Some(token)) = (self.id.clone(), self.token.clone()) else {
            return None;
        };
        self.phase = Phase::Resuming;
        Some(Request::Resume {
            session,
            resume_token: token,
            last_seq: self.cursor.last_seq(),
        })
    }

    /// Reads a frame's place in the handshake and the stream. An error means the socket's
    /// stream can't be trusted (`Loss::Untrusted`).
    pub fn frame(
        &mut self,
        frame: &Frame,
        matcher: &mut RequestMatcher,
    ) -> Result<Verdict, VoiceProtocolError> {
        match (&frame.message, self.phase) {
            (ServerMessage::Session { id, resume_token }, Phase::Identifying) => {
                self.id = Some(id.clone());
                self.token = Some(resume_token.clone());
                self.phase = Phase::Attached;
                return Ok(Verdict::Started(id.clone()));
            }
            (ServerMessage::Session { .. }, _) => {
                return Err(VoiceProtocolError(
                    "Session on a socket that did not send Identify".into(),
                ));
            }
            (ServerMessage::Resumed { resume_token }, Phase::Resuming) => {
                // The token rotates on every resume; the old one is spent.
                self.token = Some(resume_token.clone());
                let boundary = matcher.resume().map_err(|error| {
                    VoiceProtocolError(format!("the resume could not start: {error}"))
                })?;
                self.phase = Phase::Replaying(boundary);
                return Ok(Verdict::Resumed);
            }
            (ServerMessage::Resumed { .. }, _) => {
                return Err(VoiceProtocolError(
                    "Resumed on a socket that did not send Resume".into(),
                ));
            }
            (message, Phase::Resuming) => {
                return Err(VoiceProtocolError(format!(
                    "{} before Resumed",
                    message.name()
                )));
            }
            _ => {}
        }
        match frame.seq {
            Some(seq) if !self.cursor.accept(seq) => Ok(Verdict::Duplicate),
            _ => Ok(Verdict::Message),
        }
    }

    /// A settled request: true for the Done of the resume's Sync, which ends the resume. Every
    /// request the node got before the drop has been answered by now, and what it never got has
    /// gone out again.
    pub fn settled(&mut self, settled: &Settled) -> bool {
        let done = self.phase == Phase::Replaying(settled.ticket);
        if done {
            self.phase = Phase::Attached;
        }
        if let Some(timed_out) = &mut self.timed_out {
            if done {
                timed_out.resumed = true;
            } else if settled.request == timed_out.request {
                timed_out.settled = true;
            }
            if timed_out.resumed && timed_out.settled {
                self.timed_out = None;
            }
        }
        done
    }

    /// A request went unanswered for the matcher's timeout: whether it is the second time for the
    /// same request, after a resume that did not help. Once a resume has completed and a request
    /// of that name has settled since the timeout, the resume helped, and the next timeout of
    /// that name is a first again.
    pub fn timed_out(&mut self, request: &'static str) -> Loss {
        let again = self
            .timed_out
            .is_some_and(|timed_out| timed_out.request == request);
        self.timed_out = Some(TimedOut {
            request,
            resumed: false,
            settled: false,
        });
        Loss::RequestTimeout { again }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn the_delay_doubles_from_a_second_and_jitter_takes_it_to_half_or_all_of_that() {
        assert_eq!(backoff_delay(0, MAX_DELAY, 0.0), ms(500));
        assert_eq!(backoff_delay(0, MAX_DELAY, 1.0), ms(1000));
        assert_eq!(backoff_delay(3, MAX_DELAY, 0.5), ms(6000));
        assert_eq!(backoff_delay(5, MAX_DELAY, 1.0), ms(30_000));
        assert_eq!(backoff_delay(40, MAX_DELAY, 0.0), ms(15_000));
        assert_eq!(backoff_delay(2, HELD_MAX_DELAY, 1.0), ms(4000));
        assert_eq!(backoff_delay(9, HELD_MAX_DELAY, 0.0), ms(2000));
        // A jitter out of range is held to it.
        assert_eq!(backoff_delay(0, MAX_DELAY, 7.0), ms(1000));
        assert_eq!(backoff_delay(0, MAX_DELAY, f64::NAN), ms(500));
    }

    #[test]
    fn a_sink_is_retried_three_times_then_left_alone() {
        assert_eq!(sink_retry_delay(0), Some(ms(250)));
        assert_eq!(sink_retry_delay(1), Some(ms(750)));
        assert_eq!(sink_retry_delay(2), Some(ms(2000)));
        assert_eq!(sink_retry_delay(3), None);
    }
}
