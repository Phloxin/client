// Whether a media transport's path is alive, and what to do when it dies. No I/O and no clock of
// its own: callers pass the time in.
//
// The receiving and microphone sessions report Closed only when they are closed or DTLS closes,
// never when ICE loses the node, so a path that dies would leave this client in voice receiving
// and sending nothing. Each transport is watched from its ConnectTransport:
//
// - One not connected within `CONNECT_LIMIT` is lost: a new session takes its place.
// - One that connected and whose ICE then reads Disconnected is dead. The sessions' ICE timing
//   finds that 3.6 to 4.4 s after the path died (pylon-media restart.rs), and str0m has dropped
//   the pair by then: it never comes back by itself. So the restart is asked for at once, without
//   the Electron client's 4 s grace, which waits for a browser's "disconnected" that can still
//   turn back into "connected" on its own. The OS refusing a send for want of a route is the same
//   news sooner; a local address that is gone is a path no restart on this socket can bring back,
//   so it is lost at once.
// - The restart: RestartIce, then the node's new credentials to the session, which connects
//   again within `ICE_RESTART_LIMIT` or fails. Connected is the path back; a failure or a refusal
//   is the path lost, and a new session takes its place (the recovery's backoff). A RestartIce
//   left unanswered says the socket or the node is not answering, not that the path is beyond
//   repair: it is a request timeout like any other (the socket is given up and the session
//   resumed), and the matcher sends it again after the resume. One restart per transport at a
//   time. While the voice socket is down (a resume under way) the restart waits, and goes out
//   once the resume is done; one already sent when the socket went is the matcher's to answer or
//   send again after the resume.
// - A path that keeps dying is not restarted forever: the fourth death without `HEALTHY_PERIOD`
//   of the path up since the last one came back is a loss. (The Electron client restarts without
//   a bound.)

use std::time::{Duration, Instant};

use pylon_media::{IceRestartOutcome, IceState};
use pylon_voice_signal::{Outcome, ServerMessage, Ticket};
use serde_json::Value;

/// How long a transport may take from its ConnectTransport to connected.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(15);

/// How long a path must stay up after it came back for its next death to count as a first one.
/// Three times a restart's limit: each death costs some 4 s to find and up to 10 s to mend, so a
/// path that cannot stay up that long between deaths may spend up to a third of its time silent.
pub const HEALTHY_PERIOD: Duration = Duration::from_secs(30);

/// Restarts in a row, each within `HEALTHY_PERIOD` of the last time the path came back, before
/// the next death is taken as a loss instead.
pub const RESTARTS_IN_A_ROW: u32 = 3;

/// Why a transport's path is taken for dead for good: its session gives way to a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathLoss {
    /// Not connected within `CONNECT_LIMIT` of its ConnectTransport.
    NeverConnected,
    /// The restart did not connect within its limit.
    RestartFailed(String),
    /// The node refused the RestartIce, or its answer could not be used.
    RestartRefused(String),
    /// The path died again after `RESTARTS_IN_A_ROW` restarts without a healthy period between.
    RestartsInARow,
    /// The OS reaches the node from another local address now: the session's socket never will.
    AddressGone(String),
}

impl PathLoss {
    pub fn as_str(&self) -> &'static str {
        match self {
            PathLoss::NeverConnected => "not_connected",
            PathLoss::RestartFailed(_) => "restart_failed",
            PathLoss::RestartRefused(_) => "restart_refused",
            PathLoss::RestartsInARow => "restarts_in_a_row",
            PathLoss::AddressGone(_) => "address_gone",
        }
    }

    /// What more there is to say about it.
    pub fn detail(&self) -> Option<&str> {
        match self {
            PathLoss::RestartFailed(detail)
            | PathLoss::RestartRefused(detail)
            | PathLoss::AddressGone(detail) => Some(detail),
            PathLoss::NeverConnected | PathLoss::RestartsInARow => None,
        }
    }
}

/// How a connected path was found dead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Death {
    /// ICE gave the pair up.
    Ice,
    /// The OS refused a send: no route to the node.
    Route(String),
}

impl Death {
    pub fn as_str(&self) -> &'static str {
        match self {
            Death::Ice => "ice_disconnected",
            Death::Route(_) => "route_lost",
        }
    }
}

/// What a change of the path calls for, to report and act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The path died: a restart is wanted (`restart` says which in a row), or with `restart` 0
    /// none is, because the path is lost (`PathWatch::lost`).
    Dead { death: Death, restart: u32 },
    /// The path is up again, `after` its death: by the restart, or by itself before one was sent.
    Back { after: Duration, restarted: bool },
}

/// How a session's media stands: what an outage waits for before it is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Every transport asked for has connected and none is found dead.
    Flowing,
    /// A transport asked for has not connected yet.
    Waiting,
    /// A connected transport's path was found dead at this time and is not back.
    Dead(Instant),
}

impl Flow {
    /// Two transports' flows as one: a death first (the earliest), then a wait.
    pub fn and(self, other: Flow) -> Flow {
        match (self, other) {
            (Flow::Dead(a), Flow::Dead(b)) => Flow::Dead(a.min(b)),
            (Flow::Dead(at), _) | (_, Flow::Dead(at)) => Flow::Dead(at),
            (Flow::Waiting, _) | (_, Flow::Waiting) => Flow::Waiting,
            (Flow::Flowing, Flow::Flowing) => Flow::Flowing,
        }
    }
}

/// Where the transport's restart stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restart {
    None,
    /// Dead, and RestartIce to send, now or once the voice socket is back.
    Wanted,
    /// RestartIce sent.
    Asked(Ticket),
    /// The node's new credentials are with the session.
    Running,
}

/// One transport's path, from its ConnectTransport until the leave.
#[derive(Debug, Clone)]
pub struct PathWatch {
    /// When ConnectTransport went out, while not connected yet.
    connecting_since: Option<Instant>,
    connected: bool,
    /// Leaving: the transport closes on purpose.
    stopped: bool,
    /// When the path was found dead, until it is back.
    dead_since: Option<Instant>,
    restart: Restart,
    /// Restarts in a row, and when the path last came back.
    in_a_row: u32,
    back_at: Option<Instant>,
    /// Lost for good.
    lost: Option<PathLoss>,
}

impl Default for PathWatch {
    fn default() -> Self {
        Self {
            connecting_since: None,
            connected: false,
            stopped: false,
            dead_since: None,
            restart: Restart::None,
            in_a_row: 0,
            back_at: None,
            lost: None,
        }
    }
}

impl PathWatch {
    /// ConnectTransport went out at `at`.
    pub fn connecting(&mut self, at: Instant) {
        if !self.connected && self.connecting_since.is_none() {
            self.connecting_since = Some(at);
        }
    }

    /// The session connected (ICE and DTLS). Once: a restart that connects does not redo DTLS.
    pub fn connected(&mut self) {
        self.connected = true;
        self.connecting_since = None;
    }

    fn watching(&self) -> bool {
        self.connected && !self.stopped && self.lost.is_none()
    }

    /// ICE changed state at `at`.
    pub fn ice(&mut self, state: IceState, at: Instant) -> Option<Change> {
        if !self.watching() {
            return None;
        }
        match state {
            IceState::Disconnected if self.dead_since.is_none() => Some(self.died(Death::Ice, at)),
            // Back before the restart went out: the pair was checked again by something else.
            // A restart under way says so itself (`restart_ended`).
            IceState::Connected | IceState::Completed if self.restart == Restart::Wanted => {
                let since = self.dead_since.take()?;
                self.restart = Restart::None;
                self.back_at = Some(at);
                Some(Change::Back {
                    after: at.saturating_duration_since(since),
                    restarted: false,
                })
            }
            _ => None,
        }
    }

    /// The OS refused a send at `at` for want of a route; `address_gone` when it reaches the node
    /// from another local address now.
    pub fn route_lost(&mut self, error: String, address_gone: bool, at: Instant) -> Option<Change> {
        if !self.watching() {
            return None;
        }
        if address_gone {
            self.lost = Some(PathLoss::AddressGone(error.clone()));
            self.restart = Restart::None;
            let first = self.dead_since.is_none();
            self.dead_since.get_or_insert(at);
            return first.then_some(Change::Dead {
                death: Death::Route(error),
                restart: 0,
            });
        }
        if self.dead_since.is_some() {
            return None;
        }
        Some(self.died(Death::Route(error), at))
    }

    fn died(&mut self, death: Death, at: Instant) -> Change {
        self.dead_since = Some(at);
        let healthy = self
            .back_at
            .is_none_or(|back| at.saturating_duration_since(back) >= HEALTHY_PERIOD);
        self.in_a_row = if healthy { 1 } else { self.in_a_row + 1 };
        if self.in_a_row > RESTARTS_IN_A_ROW {
            self.lost = Some(PathLoss::RestartsInARow);
            return Change::Dead { death, restart: 0 };
        }
        self.restart = Restart::Wanted;
        Change::Dead {
            death,
            restart: self.in_a_row,
        }
    }

    /// When the path was found dead, until it is back.
    pub fn dead_since(&self) -> Option<Instant> {
        self.dead_since
    }

    /// Whether RestartIce is to be sent now: wanted, and the voice socket carries the session
    /// (`attached`).
    pub fn wants_restart(&self, attached: bool) -> bool {
        attached && self.restart == Restart::Wanted && self.watching()
    }

    /// Requests an immediate ICE restart on a connected transport (e.g. after OS network online
    /// or wake from sleep) without counting against consecutive death losses.
    pub fn request_restart_now(&mut self, at: Instant) -> bool {
        if !self.watching() || !self.connected || self.restart != Restart::None {
            return false;
        }
        self.dead_since.get_or_insert(at);
        self.restart = Restart::Wanted;
        true
    }

    /// RestartIce went out as `ticket`.
    pub fn asked(&mut self, ticket: Ticket) {
        if self.restart == Restart::Wanted {
            self.restart = Restart::Asked(ticket);
        }
    }

    /// The restart's request, if `ticket` is it.
    pub fn is_restart(&self, ticket: Ticket) -> bool {
        self.restart == Restart::Asked(ticket)
    }

    /// The node answered the RestartIce: its credentials went to the session.
    pub fn answered(&mut self) {
        if matches!(self.restart, Restart::Asked(_)) {
            self.restart = Restart::Running;
        }
    }

    /// The RestartIce failed: refused, its answer unusable, or the session took nothing.
    pub fn refused(&mut self, reason: String) {
        if self.restart != Restart::None {
            self.restart = Restart::None;
            self.lost.get_or_insert(PathLoss::RestartRefused(reason));
        }
    }

    /// The session's restart ended at `at`.
    pub fn restart_ended(&mut self, outcome: &IceRestartOutcome, at: Instant) -> Option<Change> {
        if self.restart != Restart::Running || !self.watching() {
            return None;
        }
        match outcome {
            IceRestartOutcome::Connected => {
                self.restart = Restart::None;
                self.back_at = Some(at);
                let since = self.dead_since.take()?;
                Some(Change::Back {
                    after: at.saturating_duration_since(since),
                    restarted: true,
                })
            }
            IceRestartOutcome::Failed { reason } => {
                self.restart = Restart::None;
                self.lost = Some(PathLoss::RestartFailed(reason.clone()));
                None
            }
            // Replaced by a newer restart, whose own end comes.
            IceRestartOutcome::Superseded => None,
        }
    }

    /// The path is closed on purpose: nothing is watched any more.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// Whether the path carries media now: connected, and not dead.
    pub fn is_up(&self) -> bool {
        self.connected && self.dead_since.is_none() && !self.stopped && self.lost.is_none()
    }

    /// How the path's media stands, for whether an outage is over.
    pub fn flow(&self) -> Flow {
        match self.dead_since {
            Some(since) => Flow::Dead(since),
            None if self.is_up() => Flow::Flowing,
            None => Flow::Waiting,
        }
    }

    /// When the path is next taken for lost if nothing changes.
    pub fn deadline(&self) -> Option<Instant> {
        if self.stopped {
            return None;
        }
        self.connecting_since.map(|since| since + CONNECT_LIMIT)
    }

    /// Why the path is lost at `now`, if it is.
    pub fn lost(&self, now: Instant) -> Option<PathLoss> {
        if self.stopped {
            return None;
        }
        if let Some(loss) = &self.lost {
            return Some(loss.clone());
        }
        self.deadline()
            .filter(|at| now >= *at)
            .map(|_| PathLoss::NeverConnected)
    }
}

/// The transport's RestartIce settled as `outcome`: the node's new credentials go to the session
/// through `restart`, or the restart is refused. One the matcher closed belongs to a session that
/// is being torn down, and changes nothing.
pub fn restart_settled(
    watch: &mut PathWatch,
    outcome: &Outcome,
    restart: impl FnOnce(&Value) -> Result<(), String>,
) {
    match outcome {
        Outcome::Answered(ServerMessage::IceRestarted { ice_parameters, .. }) => {
            match restart(ice_parameters) {
                Ok(()) => watch.answered(),
                Err(error) => watch.refused(format!("the new ICE parameters: {error}")),
            }
        }
        Outcome::Failed(error) => watch.refused(error.to_string()),
        Outcome::Closed(_) | Outcome::Superseded => {}
        other => watch.refused(format!("RestartIce ended as {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use pylon_voice_signal::{Request, RequestMatcher};
    use serde_json::json;

    use super::*;

    #[test]
    fn the_nodes_answer_goes_to_the_session_and_a_refusal_or_unusable_answer_loses_the_path() {
        let start = Instant::now();
        let (ticket, _) = tickets();
        let dead = || {
            let mut watch = connected(start);
            watch.ice(IceState::Disconnected, start);
            watch.asked(ticket);
            watch
        };
        let answer = Outcome::Answered(
            serde_json::from_value(json!({ "IceRestarted": {
                "transport": 3, "ice_parameters": { "usernameFragment": "u", "password": "p" }
            }}))
            .unwrap(),
        );
        let mut given = None;
        let mut watch = dead();
        restart_settled(&mut watch, &answer, |ice| {
            given = Some(ice.clone());
            Ok(())
        });
        assert_eq!(given.unwrap()["usernameFragment"], "u");
        assert!(!watch.is_restart(ticket), "the session has it now");
        assert_eq!(watch.lost(start), None);

        let mut unusable = dead();
        restart_settled(&mut unusable, &answer, |_| Err("no password".into()));
        assert_eq!(
            unusable.lost(start).map(|l| l.as_str()),
            Some("restart_refused")
        );

        let refusal: ServerMessage = serde_json::from_value(json!({ "Error": {
            "object": { "Transport": 3 }, "code": "NotFound", "message": "no"
        }}))
        .unwrap();
        let mut matcher = RequestMatcher::default();
        matcher
            .request(Request::RestartIce {
                transport: pylon_voice_signal::LocalId(3),
            })
            .unwrap();
        matcher.handle(&refusal);
        let failed = matcher.take_settled().remove(0).outcome;
        let mut refused = dead();
        restart_settled(&mut refused, &failed, |_| panic!("nothing to give"));
        assert_eq!(
            refused.lost(start).map(|l| l.as_str()),
            Some("restart_refused")
        );

        // The session being torn down closed it: nothing changes.
        let mut closing = dead();
        restart_settled(&mut closing, &Outcome::Closed("leaving".into()), |_| {
            panic!("nothing to give")
        });
        assert_eq!(closing.lost(start), None);
    }

    /// Two tickets the matcher hands out, for the restarts' requests.
    fn tickets() -> (Ticket, Ticket) {
        let mut matcher = RequestMatcher::default();
        let restart = |matcher: &mut RequestMatcher| {
            matcher
                .request(Request::RestartIce {
                    transport: pylon_voice_signal::LocalId(1),
                })
                .unwrap()
        };
        (restart(&mut matcher), restart(&mut matcher))
    }

    fn connected(start: Instant) -> PathWatch {
        let mut watch = PathWatch::default();
        watch.connecting(start);
        watch.connected();
        watch
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn a_transport_not_connected_within_15_s_of_its_connect_is_lost() {
        let start = Instant::now();
        let mut watch = PathWatch::default();
        assert_eq!(watch.deadline(), None);
        watch.connecting(start);
        // A ConnectTransport sent again does not move the deadline.
        watch.connecting(start + Duration::from_secs(5));
        assert_eq!(watch.deadline(), Some(start + CONNECT_LIMIT));
        // ICE giving the pair up before the connect is no death and wants no restart: the
        // session checks it again until the limit.
        assert_eq!(watch.ice(IceState::Disconnected, start + ms(3_000)), None);
        assert!(!watch.wants_restart(true));
        assert_eq!(watch.lost(start + ms(14_999)), None);
        assert_eq!(
            watch.lost(start + CONNECT_LIMIT),
            Some(PathLoss::NeverConnected)
        );
        assert!(!watch.is_up());

        let watch = connected(start);
        assert_eq!(watch.deadline(), None);
        assert_eq!(watch.lost(start + Duration::from_secs(600)), None);
        assert!(watch.is_up());
    }

    #[test]
    fn a_connected_path_found_dead_wants_a_restart_at_once_however_long_it_stays_disconnected() {
        let start = Instant::now();
        let at = |n: u64| start + ms(n);
        let mut watch = connected(start);
        assert_eq!(
            watch.ice(IceState::Disconnected, at(1_000)),
            Some(Change::Dead {
                death: Death::Ice,
                restart: 1
            })
        );
        assert!(!watch.is_up());
        assert!(watch.wants_restart(true));
        // Disconnected for any time is no loss by itself: only the restart's end decides.
        assert_eq!(watch.lost(at(600_000)), None);
        assert_eq!(watch.deadline(), None);
        // A second Disconnected changes nothing.
        assert_eq!(watch.ice(IceState::Disconnected, at(2_000)), None);
    }

    #[test]
    fn a_restart_that_connects_brings_the_path_back_and_says_how_long_it_was_dead() {
        let start = Instant::now();
        let at = |n: u64| start + ms(n);
        let (ticket, other) = tickets();
        let mut watch = connected(start);
        watch.ice(IceState::Disconnected, at(1_000));
        watch.asked(ticket);
        assert!(!watch.wants_restart(true), "one restart at a time");
        assert!(watch.is_restart(ticket) && !watch.is_restart(other));
        watch.answered();
        // ICE checking and connecting again: the restart's own end says the path is back.
        assert_eq!(watch.ice(IceState::Checking, at(1_200)), None);
        assert_eq!(watch.ice(IceState::Completed, at(1_300)), None);
        assert!(!watch.is_up());
        // A superseded restart is no failure.
        assert_eq!(
            watch.restart_ended(&IceRestartOutcome::Superseded, at(1_300)),
            None
        );
        assert_eq!(watch.lost(at(1_300)), None);
        assert_eq!(
            watch.restart_ended(&IceRestartOutcome::Connected, at(1_350)),
            Some(Change::Back {
                after: ms(350),
                restarted: true
            })
        );
        assert!(watch.is_up());
        assert!(!watch.wants_restart(true));
        assert_eq!(watch.lost(at(100_000)), None);
    }

    #[test]
    fn a_restart_that_fails_or_is_refused_loses_the_path() {
        let start = Instant::now();
        let at = |n: u64| start + ms(n);
        let (ticket, _) = tickets();
        let dead = || {
            let mut watch = connected(start);
            watch.ice(IceState::Disconnected, at(1_000));
            watch.asked(ticket);
            watch
        };

        let mut failed = dead();
        failed.answered();
        let outcome = IceRestartOutcome::Failed {
            reason: "not connected within 10000 ms".into(),
        };
        assert_eq!(failed.restart_ended(&outcome, at(11_000)), None);
        assert_eq!(
            failed.lost(at(11_000)),
            Some(PathLoss::RestartFailed(
                "not connected within 10000 ms".into()
            ))
        );
        assert!(!failed.wants_restart(true));

        let mut refused = dead();
        refused.refused("RestartIce failed: Transport 3 NotFound".into());
        assert_eq!(
            refused.lost(at(1_100)).map(|loss| loss.as_str()),
            Some("restart_refused")
        );

        // One still waiting for its answer, however long, is the matcher's timeout's to judge:
        // the path is not lost for it.
        let waiting = dead();
        assert_eq!(waiting.lost(at(60_000)), None);
        assert!(waiting.is_restart(ticket));
    }

    #[test]
    fn a_path_dead_or_waiting_holds_an_outage_open_and_two_flows_are_as_the_worse() {
        let start = Instant::now();
        let mut watch = PathWatch::default();
        assert_eq!(watch.flow(), Flow::Waiting);
        watch.connecting(start);
        assert_eq!(watch.flow(), Flow::Waiting);
        watch.connected();
        assert_eq!(watch.flow(), Flow::Flowing);
        watch.ice(IceState::Disconnected, start + ms(4_000));
        assert_eq!(watch.flow(), Flow::Dead(start + ms(4_000)));
        let early = Flow::Dead(start);
        assert_eq!(Flow::Flowing.and(Flow::Flowing), Flow::Flowing);
        assert_eq!(Flow::Flowing.and(Flow::Waiting), Flow::Waiting);
        assert_eq!(Flow::Waiting.and(watch.flow()), watch.flow());
        assert_eq!(watch.flow().and(early), early);
    }

    #[test]
    fn a_restart_waits_while_the_voice_socket_is_down_and_goes_once_it_is_back() {
        let start = Instant::now();
        let (ticket, _) = tickets();
        let mut watch = connected(start);
        watch.ice(IceState::Disconnected, start + ms(1_000));
        // Detached: not sent, still wanted.
        assert!(!watch.wants_restart(false));
        assert_eq!(watch.lost(start + ms(30_000)), None);
        // Resumed: it goes.
        assert!(watch.wants_restart(true));
        watch.asked(ticket);
        // One sent before a drop stays the matcher's: it is neither sent again from here nor lost
        // while the socket is down.
        assert!(!watch.wants_restart(false) && !watch.wants_restart(true));
        assert!(watch.is_restart(ticket));
        watch.answered();
        assert_eq!(
            watch.restart_ended(&IceRestartOutcome::Connected, start + ms(25_000)),
            Some(Change::Back {
                after: ms(24_000),
                restarted: true
            })
        );
    }

    #[test]
    fn a_path_back_before_its_restart_went_out_needs_none() {
        let start = Instant::now();
        let mut watch = connected(start);
        watch.ice(IceState::Disconnected, start + ms(1_000));
        assert_eq!(
            watch.ice(IceState::Completed, start + ms(1_500)),
            Some(Change::Back {
                after: ms(500),
                restarted: false
            })
        );
        assert!(watch.is_up());
        assert!(!watch.wants_restart(true));
    }

    #[test]
    fn the_fourth_death_without_30_s_of_health_between_is_a_loss() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let (ticket, _) = tickets();
        let mut watch = connected(start);
        let cycle = |watch: &mut PathWatch, dies: u64| {
            let change = watch.ice(IceState::Disconnected, at(dies));
            if watch.wants_restart(true) {
                watch.asked(ticket);
                watch.answered();
                watch.restart_ended(&IceRestartOutcome::Connected, at(dies + 1));
            }
            change
        };
        let restart = |n| {
            Some(Change::Dead {
                death: Death::Ice,
                restart: n,
            })
        };
        assert_eq!(cycle(&mut watch, 10), restart(1));
        // Up for 29 s, then dead again: a second in a row.
        assert_eq!(cycle(&mut watch, 40), restart(2));
        assert_eq!(cycle(&mut watch, 50), restart(3));
        // A fourth: lost, no restart.
        assert_eq!(cycle(&mut watch, 60), restart(0));
        assert_eq!(watch.lost(at(60)), Some(PathLoss::RestartsInARow));

        // Up for 30 s or more between deaths: each counts as a first.
        let mut steady = connected(start);
        for dies in [10, 41, 72, 103, 134] {
            assert_eq!(cycle(&mut steady, dies), restart(1));
        }
        assert_eq!(steady.lost(at(200)), None);
    }

    #[test]
    fn no_route_is_a_death_found_at_once_and_a_gone_address_a_loss() {
        let start = Instant::now();
        let mut watch = connected(start);
        assert_eq!(
            watch.route_lost("Network is unreachable".into(), false, start + ms(500)),
            Some(Change::Dead {
                death: Death::Route("Network is unreachable".into()),
                restart: 1
            })
        );
        assert!(watch.wants_restart(true));
        // ICE finding it dead afterwards is the same death.
        assert_eq!(watch.ice(IceState::Disconnected, start + ms(4_000)), None);

        let mut gone = connected(start);
        assert_eq!(
            gone.route_lost("Address not available".into(), true, start + ms(500)),
            Some(Change::Dead {
                death: Death::Route("Address not available".into()),
                restart: 0
            })
        );
        assert!(!gone.wants_restart(true));
        assert_eq!(
            gone.lost(start + ms(500)),
            Some(PathLoss::AddressGone("Address not available".into()))
        );
        // Before the transport connected, its connect limit decides.
        let mut connecting = PathWatch::default();
        connecting.connecting(start);
        assert_eq!(
            connecting.route_lost("Network is unreachable".into(), true, start + ms(500)),
            None
        );
        assert_eq!(connecting.lost(start + ms(500)), None);
    }

    #[test]
    fn a_path_closed_on_purpose_is_never_lost_or_restarted() {
        let start = Instant::now();
        let mut watch = PathWatch::default();
        watch.connecting(start);
        watch.stop();
        assert_eq!(watch.lost(start + Duration::from_secs(60)), None);
        assert!(!watch.is_up());
        let mut leaving = connected(start);
        leaving.stop();
        assert_eq!(leaving.ice(IceState::Disconnected, start + ms(10)), None);
        assert!(!leaving.wants_restart(true));
    }
}
