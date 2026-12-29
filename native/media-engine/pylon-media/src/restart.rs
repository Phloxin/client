// Restarting ICE on a receiving, microphone or (in a call) video session's transport, after its path died while the
// signalling lived: the node gives the transport new ICE credentials (`RestartIce`, answered with
// `IceRestarted`), the session checks the same pair again with them, and DTLS, SRTP and everything
// above carry on as they were. The node is ICE-lite and keeps its DTLS through an ICE
// disconnection, so nothing but connectivity is new.
//
// And how soon those sessions find a path dead. The node is ICE-lite: it never checks the path
// itself, and on an idle transport it sends nothing but the answers to our checks (sender reports
// only for a consumer that sent in the last 2 s, receiver reports only once a producer received).
// So the only evidence that holds in an empty channel, a muted one or DTX silence is our own STUN
// checks going unanswered, and str0m gives a pair up after `retransmits` of them in a row. Its own
// timing (250 ms, at most 3 s apart, 9 of them) checks a working pair every 3 s and gives a dead
// one up 21.5 s after its first unanswered check, 21.5 to 24.5 s after the path died. `VOICE_STUN`
// checks every 800 ms and gives up 3.6 s after the first unanswered check, so a path that dies is
// found dead 3.6 to 4.4 s after it died.
// A stall shorter than about 2.8 s loses at most four checks in a row and passes unnoticed; with
// 5 % loss each way a check goes unanswered 9.75 % of the time, and five in a row come about once
// in 25 hours. The sidecar's `Engine` keeps str0m's timing: this is for the receiving and
// microphone sessions and for an engine opened in a call.

use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use str0m::ice::IceCreds;

use crate::{Error, IceState};

/// How a session checks its path with STUN: the first retransmission's wait, the longest wait
/// between two checks, and how many checks in a row go unanswered before the pair is given up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StunTiming {
    pub initial_rto: Duration,
    pub max_rto: Duration,
    pub retransmits: usize,
}

/// The timing of the sessions of a call (see the top of this file).
pub(crate) const VOICE_STUN: StunTiming = StunTiming {
    initial_rto: Duration::from_millis(200),
    max_rto: Duration::from_millis(800),
    retransmits: 5,
};

impl StunTiming {
    fn apply(self, config: &mut str0m::RtcConfig) {
        config.set_initial_stun_rto(self.initial_rto);
        config.set_max_stun_rto(self.max_rto);
        config.set_max_stun_retransmits(self.retransmits);
    }
}

/// What a timing makes of a path, as str0m reckons it (crates/is: `CandidatePair::
/// next_binding_attempt` and `is_still_possible`).
#[cfg(test)]
impl StunTiming {
    /// The wait before a pair's next check after `sent` of them, as str0m reckons it.
    fn resend_delay(self, sent: usize) -> Duration {
        let doublings = (sent.max(1) - 1).min(self.retransmits).min(16) as u32;
        self.initial_rto.saturating_mul(1 << doublings).min(self.max_rto)
    }

    /// How often a working pair is checked.
    pub fn keepalive(self) -> Duration {
        self.resend_delay(self.retransmits)
    }

    /// From the first check of a working pair that goes unanswered to the pair given up: the next
    /// check comes a keepalive later, and once one has waited longer than half the longest wait
    /// they come closer, from the second retransmission's wait up; after the last the pair waits
    /// a keepalive more for an answer.
    pub fn gives_up_after(self) -> Duration {
        let closer: Duration = (2..self.retransmits).map(|sent| self.resend_delay(sent)).sum();
        self.keepalive() + closer + self.keepalive()
    }
}

/// Sets the STUN timing of a session of a call.
pub(crate) fn voice_ice_timing(config: &mut str0m::RtcConfig) {
    #[cfg(test)]
    if let Some(timing) = TEST_TIMING.get() {
        timing.apply(config);
        return;
    }
    VOICE_STUN.apply(config);
}

/// How long a restart may take to connect again before it is reported failed, as long as the
/// Electron client waits before it rebuilds the session.
pub const ICE_RESTART_LIMIT: Duration = Duration::from_secs(10);

/// How one ICE restart ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum IceRestartOutcome {
    /// The path is connected again with the new credentials.
    Connected,
    /// Not connected within the restart's limit. Until then the session checks the pair again
    /// each time ICE gives it up, so a path that comes back late in the limit is still taken. The
    /// session goes on: a later restart, or a new session, is the caller's choice.
    Failed { reason: String },
    /// A newer restart replaced this one before it ended.
    Superseded,
}

/// The node's new credentials for the transport, from `IceRestarted`'s `ice_parameters`.
pub(crate) fn remote_credentials(ice_parameters: &Value) -> Result<IceCreds, Error> {
    let text = |key: &str| {
        ice_parameters[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| Error::invalid(format!("ice_parameters has no {key}")))
    };
    let ufrag = text("usernameFragment")?;
    let pass = text("password")?;
    // The session always controls, which only an ICE-lite node leaves it.
    if ice_parameters["iceLite"] == false {
        return Err(Error::invalid("ice_parameters say the node is not ICE-lite"));
    }
    Ok(IceCreds { ufrag, pass })
}

/// The restart under way on a session's thread, if any.
#[derive(Debug, Default)]
pub(crate) struct Restarts {
    /// When the restart under way began and when it is given up.
    pending: Option<(Instant, Instant)>,
    /// When the latest restart began, ended or not.
    began: Option<Instant>,
}

impl Restarts {
    /// A restart begins at `now`, to connect within `within`. What became of the one it replaces.
    pub fn begin(&mut self, now: Instant, within: Duration) -> Option<IceRestartOutcome> {
        self.began = Some(now);
        self.pending.replace((now, now + within)).map(|_| IceRestartOutcome::Superseded)
    }

    /// ICE changed state: whether the restart under way connected. ICE giving the pair up ends
    /// nothing: the session checks it again (`Link::recheck`), and only the limit fails it.
    pub fn ice(&mut self, state: IceState) -> Option<IceRestartOutcome> {
        self.pending?;
        match state {
            IceState::Connected | IceState::Completed => {
                self.pending = None;
                Some(IceRestartOutcome::Connected)
            }
            IceState::Disconnected | IceState::New | IceState::Checking => None,
        }
    }

    /// Whether a restart is under way.
    pub fn under_way(&self) -> bool {
        self.pending.is_some()
    }

    /// When the restart under way is given up.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending.map(|(_, deadline)| deadline)
    }

    /// The restart under way failed if its limit has passed at `now`.
    pub fn expired(&mut self, now: Instant) -> Option<IceRestartOutcome> {
        let (began, deadline) = self.pending?;
        if now < deadline {
            return None;
        }
        self.pending = None;
        let ms = deadline.saturating_duration_since(began).as_millis();
        Some(IceRestartOutcome::Failed { reason: format!("not connected within {ms} ms") })
    }

    /// When the latest restart began, ended or not.
    pub fn began(&self) -> Option<Instant> {
        self.began
    }
}

/// A timing that gives a dead pair up within about a second and a half, for the tests that cut a
/// path and only need it found dead.
#[cfg(test)]
pub(crate) const QUICK_STUN: StunTiming = StunTiming {
    initial_rto: Duration::from_millis(100),
    max_rto: Duration::from_millis(300),
    retransmits: 4,
};

/// str0m's own timing, which the sidecar's `Engine` keeps.
#[cfg(test)]
pub(crate) const STR0M_STUN: StunTiming = StunTiming {
    initial_rto: Duration::from_millis(250),
    max_rto: Duration::from_millis(3000),
    retransmits: 9,
};

#[cfg(test)]
thread_local! {
    /// Sessions opened on this thread check their path with this timing instead of `VOICE_STUN`.
    pub(crate) static TEST_TIMING: std::cell::Cell<Option<StunTiming>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_nodes_ice_parameters_give_the_remote_credentials() {
        let creds = remote_credentials(&json!({ "usernameFragment": "u", "password": "p", "iceLite": true })).unwrap();
        assert_eq!((creds.ufrag.as_str(), creds.pass.as_str()), ("u", "p"));
        assert!(remote_credentials(&json!({ "usernameFragment": "u", "password": "p" })).is_ok());
        assert!(remote_credentials(&json!({ "usernameFragment": "", "password": "p" })).is_err());
        assert!(remote_credentials(&json!({ "usernameFragment": "u" })).is_err());
        assert!(remote_credentials(&json!({ "usernameFragment": "u", "password": "p", "iceLite": false })).is_err());
    }

    #[test]
    fn a_restart_ends_once_connected_failed_or_replaced() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut restarts = Restarts::default();
        // No restart under way: ICE changes and time passing end nothing.
        assert_eq!(restarts.ice(IceState::Completed), None);
        assert_eq!(restarts.expired(at(60_000)), None);

        assert_eq!(restarts.begin(start, Duration::from_secs(10)), None);
        assert_eq!(restarts.deadline(), Some(at(10_000)));
        assert_eq!(restarts.ice(IceState::Checking), None);
        assert_eq!(restarts.expired(at(9_999)), None);
        assert_eq!(restarts.ice(IceState::Completed), Some(IceRestartOutcome::Connected));
        assert_eq!(restarts.deadline(), None);

        assert_eq!(restarts.begin(at(20_000), Duration::from_secs(10)), None);
        assert_eq!(restarts.begin(at(21_000), Duration::from_secs(2)), Some(IceRestartOutcome::Superseded));
        assert_eq!(restarts.expired(at(22_999)), None);
        assert_eq!(restarts.expired(at(23_000)), Some(IceRestartOutcome::Failed { reason: "not connected within 2000 ms".into() }));
        assert_eq!(restarts.expired(at(30_000)), None);

        // ICE giving the pair up while the restart runs is not its end: only the limit is.
        restarts.begin(at(40_000), Duration::from_secs(10));
        assert_eq!(restarts.ice(IceState::Disconnected), None);
        assert!(restarts.under_way());
        assert_eq!(restarts.ice(IceState::Checking), None);
        assert_eq!(restarts.ice(IceState::Connected), Some(IceRestartOutcome::Connected));
        assert!(!restarts.under_way());
    }

    #[test]
    fn the_voice_timing_finds_a_dead_path_within_five_seconds_where_str0ms_takes_over_twenty() {
        // The figures the top of this file gives, from str0m's own reckoning.
        assert_eq!(VOICE_STUN.keepalive(), Duration::from_millis(800));
        assert_eq!(VOICE_STUN.gives_up_after(), Duration::from_millis(3_600));
        assert!(VOICE_STUN.gives_up_after() + VOICE_STUN.keepalive() <= Duration::from_secs(5));
        assert_eq!(STR0M_STUN.keepalive(), Duration::from_secs(3));
        assert_eq!(STR0M_STUN.gives_up_after(), Duration::from_millis(21_500));
        assert_eq!(QUICK_STUN.gives_up_after(), Duration::from_millis(1_100));
    }
}
