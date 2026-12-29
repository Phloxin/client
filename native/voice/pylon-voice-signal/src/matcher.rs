// Pairs answers and errors with requests.
//
// The protocol has no request ids, and no rule that every request gets one reply. The session
// handles requests strictly in order. A request that fails is answered with Error, which names
// the object it is about. One that succeeds is answered only when it has something to report:
//
//   Identify                           RoutingParams, pushed once identify succeeds
//                                      (after Session; failure closes with 4003)
//   SetCapabilities                    the first Channel snapshot: the session is ready
//   Sync { callback }                  Done { callback }
//   CreateTransport { new_transport }  Transport { transport: new_transport, parameters }
//   ConnectTransport { transport }     TransportConnected { transport }
//   RestartIce { transport }           IceRestarted { transport, ice_parameters }
//   CloseTransport { transport }       TransportClosed { transport }, after a Closed for
//                                      what was on it (only if anything was)
//   CreateSource { new_node }          Source { node: new_node }
//   CreateSink { new_node }            Sink { node: new_node }
//   Close { node }                     Closed { nodes: [node] }, if the node was still alive
//
// ConfigureSink, SetSourcePaused, RequestKeyFrame, SetSpeaking and Group have no success answer.
// A request on one of our ids that is no longer alive (closed, or its create failed) gets nothing
// at all, not even an Error.
//
// So the matcher pairs by what an answer or Error is about, not by position:
//   request(message)         waits for the answer above, found by its key (the transport), or
//                            for an Error naming the request's object
//   create(create)           the same for CreateTransport, CreateSource or CreateSink, around a
//                            new id from the counter
//   sync()                   a bare Sync, around a new id
//   request_synced(message)  a request without a success answer, with a Sync right behind it:
//                            Done means it went through, and an Error naming its object before
//                            that Done means it didn't
//   notify(message)          sends one and forgets it
//
// Close goes out with notify and is never waited for: a source or sink can close on the server
// before our Close is handled, and that Close then gets no answer. Every Closed is applied as an
// event instead. An Error no request claims is handed back to the caller (`Handled::Event`): one
// on a transport, source or sink is a notified request failing, to log; one on the session means
// the node refused something no request can be told apart by (see `error_objects`), and the
// caller ends the session over it.
//
// No I/O: frames to send collect in `take_outgoing`, settled requests in `take_settled`. The
// caller asks `deadline` when the oldest request times out and calls `poll_timeout` then.
//
// A session outlives its socket (resume). `detach` parks the requests still waiting while the
// socket is gone. After Resumed, the replayed stream answers every one the server got, like any
// answer; `resume` sends a Sync behind the replay, and whatever is still waiting when its Done
// arrives was lost with the socket and goes out again (see `resume`).

use std::{
    collections::VecDeque,
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    ids::LocalId,
    message::{Create, ErrorCode, ErrorObject, Request, RequestError, ServerMessage},
};

/// How long the oldest waiting request may go unanswered by default.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

/// Notified requests a resume may still have to send again.
const NOTIFIED_LIMIT: usize = 256;

/// Names one request for its whole life, across resends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ticket(u64);

/// A request the server answered with Error. Not fatal: the socket stays open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRequestError {
    /// The request's name.
    pub request: &'static str,
    pub error: RequestError,
}

impl VoiceRequestError {
    /// The source this request needed is gone, or never was in the channel: a NotFound on the
    /// source or sink it was about (a CreateSink names its new sink). Expected for a CreateSink
    /// racing SourcesRemoved.
    pub fn source_gone(&self) -> bool {
        self.error.code == ErrorCode::NotFound
            && matches!(
                self.error.object,
                ErrorObject::Sink(_) | ErrorObject::Source(_)
            )
    }

    /// Refused for want of a stream lease.
    pub fn denied(&self) -> bool {
        self.error.code == ErrorCode::Denied
    }

    /// This client is too old (or too new) for the node's E2EE. No rejoin fixes it.
    pub fn update_required(&self) -> bool {
        self.error.code == ErrorCode::UpdateRequired
    }
}

impl fmt::Display for VoiceRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = if self.error.message.is_empty() {
            self.error.code.to_string()
        } else {
            self.error.message.clone()
        };
        write!(
            f,
            "{} failed: {} {} ({detail})",
            self.request, self.error.object, self.error.code
        )
    }
}

impl std::error::Error for VoiceRequestError {}

/// The server sent an answer no request is waiting for, or a request was lost in a way that
/// can't be repaired. Client and server disagree about the stream: the session is unusable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceProtocolError(pub String);

impl fmt::Display for VoiceProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VoiceProtocolError {}

/// How a request ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Its answer: the Channel snapshot for SetCapabilities, Transport for CreateTransport, and
    /// so on (Done for a bare Sync).
    Answered(ServerMessage),
    /// A request settled by a Sync went through, or a resume's Sync came back.
    Done,
    /// The server answered with Error.
    Failed(VoiceRequestError),
    /// Lost with its socket and can't be sent again (Identify, SetCapabilities).
    Lost(VoiceProtocolError),
    /// An older resume's Sync, lost with its socket: a newer resume's Done settled things.
    Superseded,
    /// The matcher was closed with this reason before an answer came.
    Closed(String),
}

/// One settled request.
#[derive(Debug, Clone, PartialEq)]
pub struct Settled {
    pub ticket: Ticket,
    /// The request's name.
    pub request: &'static str,
    pub outcome: Outcome,
}

/// Why a request was not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatcherError {
    /// Closed for good, with this reason.
    Closed(String),
    /// The socket is gone and the session may be resumed; with this reason.
    Detached(String),
    /// `request` for a message without a success answer to wait for.
    NoSuccessAnswer(&'static str),
    /// `request_synced` or `notify` for a message that has an answer of its own.
    HasAnswer(&'static str),
    /// A message that names a new id: those take theirs from the counter (`create`, `sync`).
    NamesNewId(&'static str),
    /// The counter reached the range the node hands out itself.
    IdsExhausted,
    /// SetSpeaking before the session is ready, which the node refuses on the session.
    NotReady(&'static str),
    /// SetSpeaking with a bit the node doesn't know, which it refuses on the session.
    UnknownSpeakingFlags(u32),
}

impl fmt::Display for MatcherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MatcherError::Closed(reason) | MatcherError::Detached(reason) => f.write_str(reason),
            MatcherError::NoSuccessAnswer(name) => {
                write!(f, "{name} has no success answer to wait for")
            }
            MatcherError::HasAnswer(name) => {
                write!(f, "{name} gets an answer; send it with request()")
            }
            MatcherError::NamesNewId(name) => {
                write!(f, "{name} names a new id; send it with create() or sync()")
            }
            MatcherError::IdsExhausted => f.write_str("this session has used up its LocalIds"),
            MatcherError::NotReady(name) => write!(f, "{name} before the session is ready"),
            MatcherError::UnknownSpeakingFlags(bits) => {
                write!(f, "SetSpeaking with flags {bits:#x} the node does not know")
            }
        }
    }
}

impl std::error::Error for MatcherError {}

/// What `handle` did with a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Handled {
    /// Only an answer (or an Error a request claimed), consumed here.
    Answer,
    /// An answer nothing was waiting for, consumed here: client and server disagree about the
    /// stream, so the session is unusable.
    Unexpected(VoiceProtocolError),
    /// For the caller to apply: an event (Channel and Closed included, whatever they settled
    /// here), an unknown message, or an Error no request claims.
    Event,
}

/// The answer each request waits for on success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    RoutingParams,
    Channel,
    Done,
    TransportConnected,
    IceRestarted,
    Transport,
    TransportClosed,
    Source,
    Sink,
}

impl Answer {
    fn of(message: &ServerMessage) -> Option<Self> {
        Some(match message {
            ServerMessage::RoutingParams { .. } => Answer::RoutingParams,
            ServerMessage::Channel(_) => Answer::Channel,
            ServerMessage::Done { .. } => Answer::Done,
            ServerMessage::TransportConnected { .. } => Answer::TransportConnected,
            ServerMessage::IceRestarted { .. } => Answer::IceRestarted,
            ServerMessage::Transport { .. } => Answer::Transport,
            ServerMessage::TransportClosed { .. } => Answer::TransportClosed,
            ServerMessage::Source { .. } => Answer::Source,
            ServerMessage::Sink { .. } => Answer::Sink,
            _ => return None,
        })
    }

    /// What finds the request an answer is for. RoutingParams and Channel need no key: a socket
    /// sends one Identify and one SetCapabilities.
    fn key(message: &ServerMessage) -> Option<LocalId> {
        match message {
            ServerMessage::Done { callback } => Some(*callback),
            ServerMessage::Transport { transport, .. }
            | ServerMessage::TransportConnected { transport }
            | ServerMessage::IceRestarted { transport, .. }
            | ServerMessage::TransportClosed { transport } => Some(*transport),
            ServerMessage::Source { node, .. } | ServerMessage::Sink { node, .. } => Some(*node),
            _ => None,
        }
    }
}

/// The answer a request waits for on success. Close is left out on purpose: its answer is
/// applied as an event, never waited for.
fn success_answer(request: &Request) -> Option<Answer> {
    Some(match request {
        Request::Identify { .. } => Answer::RoutingParams,
        Request::SetCapabilities { .. } => Answer::Channel,
        Request::Sync { .. } => Answer::Done,
        Request::ConnectTransport { .. } => Answer::TransportConnected,
        Request::RestartIce { .. } => Answer::IceRestarted,
        Request::CreateTransport { .. } => Answer::Transport,
        Request::CloseTransport { .. } => Answer::TransportClosed,
        Request::CreateSource { .. } => Answer::Source,
        Request::CreateSink { .. } => Answer::Sink,
        _ => return None,
    })
}

/// The key of the answer a request waits for.
fn request_key(request: &Request) -> Option<LocalId> {
    match request {
        Request::Sync { callback } => Some(*callback),
        Request::CreateTransport { new_transport, .. } => Some(*new_transport),
        Request::ConnectTransport { transport, .. }
        | Request::RestartIce { transport }
        | Request::CloseTransport { transport } => Some(*transport),
        Request::CreateSource { new_node, .. } | Request::CreateSink { new_node, .. } => {
            Some(*new_node)
        }
        _ => None,
    }
}

/// The objects an Error about this request can name (pylon-sfu session.rs `dispatch` and
/// session/pending.rs).
///
/// Only SetCapabilities and Group requests claim an Error on the session. The node refuses other
/// requests there too: a new id not above every earlier one or in its own range, a target id it
/// never saw, SetSpeaking with a bit it doesn't know, and (before ready) anything but the
/// transports and creates. The counter gives every new id, the refusals here
/// (`MatcherError::NotReady`, `UnknownSpeakingFlags`) keep SetSpeaking right, and callers aim
/// requests only at ids the node answered with; a refusal on the session that comes anyway is a
/// disagreement about the session, left unclaimed (`Handled::Event`) for the caller to end the
/// session over.
fn error_objects(request: &Request) -> Vec<ErrorObject> {
    match request {
        Request::SetCapabilities { .. } | Request::Group(_) => vec![ErrorObject::Session],
        Request::CreateTransport { new_transport, .. } => {
            vec![ErrorObject::Transport(*new_transport)]
        }
        // A transport request aimed at one of our sources or sinks is refused on what the id
        // really is (pylon-sfu session.rs `check_is_transport`).
        Request::ConnectTransport { transport, .. }
        | Request::RestartIce { transport }
        | Request::CloseTransport { transport } => vec![
            ErrorObject::Transport(*transport),
            ErrorObject::Source(*transport),
            ErrorObject::Sink(*transport),
        ],
        // Every create failure names the new node: not the source a sink was for, not the
        // source being replaced, not the transport it names.
        Request::CreateSource { new_node, .. } => vec![ErrorObject::Source(*new_node)],
        Request::CreateSink { new_node, .. } => vec![ErrorObject::Sink(*new_node)],
        // The node is named as what it really is, so a ConfigureSink sent to a source fails on
        // Source, a SetSourcePaused sent to a sink on Sink, either sent to a transport on
        // Transport (session.rs `not_a_sink`, `not_a_source`).
        Request::ConfigureSink { node, .. }
        | Request::SetSourcePaused { node, .. }
        | Request::RequestKeyFrame { node } => vec![
            ErrorObject::Source(*node),
            ErrorObject::Sink(*node),
            ErrorObject::Transport(*node),
        ],
        _ => Vec::new(),
    }
}

/// Whether the node refuses `request` on the session before the session is ready, where nothing
/// could claim the refusal: SetSpeaking is sent and forgotten.
fn needs_ready(request: &Request) -> bool {
    matches!(request, Request::SetSpeaking { .. })
}

/// Whether the message names a new id, which has to come from the counter.
fn names_new_id(request: &Request) -> bool {
    matches!(
        request,
        Request::Sync { .. }
            | Request::CreateTransport { .. }
            | Request::CreateSource { .. }
            | Request::CreateSink { .. }
    )
}

struct Entry {
    ticket: Ticket,
    request: &'static str,
    answer: Answer,
    key: Option<LocalId>,
    objects: Vec<ErrorObject>,
    /// The frames it went out as.
    messages: Vec<Request>,
    /// A create's, to build it again around a new id.
    create: Option<Create>,
    /// Settled by a Sync: its success is `Outcome::Done`.
    synced: bool,
    /// A synced request its Error already settled, kept until its Done so that Done is
    /// accounted for.
    failed: bool,
    /// Sent before the last resume, so it may never have reached the server.
    in_doubt: bool,
    /// A resume's Sync.
    boundary: bool,
}

/// A notified request not known to have arrived yet. `mark` is the newest id when it went out.
/// An answer naming a newer id (Done, Transport, Source, Sink) is for a request sent after it on
/// the same socket, so it arrived too. One in doubt (sent before a resume) only counts ids up to
/// `doubt_until`, the newest id before that resume: a later one went out on another socket. Kept
/// so a resume can send a lost one again; both are harmless twice (a Close of a closed node is
/// dropped).
struct Notified {
    message: Request,
    mark: u32,
    in_doubt: bool,
    doubt_until: u32,
}

/// Where the clock comes from: `Instant::now` unless a test gives its own.
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Pairs one voice session's answers and errors with its requests. One per session, kept across
/// a resume: its id counter must keep rising.
pub struct RequestMatcher {
    /// Waiting, oldest first.
    pending: Vec<Entry>,
    last_id: u32,
    next_ticket: u64,
    ready: bool,
    timeout: Duration,
    clock: Clock,
    /// The oldest request and when it times out.
    armed: Option<(Ticket, Instant)>,
    closed: Option<String>,
    /// Set while detached: the socket is gone, the session may be resumed.
    detached: Option<String>,
    /// The newest resume's Sync. Only its Done sorts out what was lost.
    boundary: Option<Ticket>,
    notified: VecDeque<Notified>,
    outgoing: Vec<Request>,
    settled: Vec<Settled>,
}

impl Default for RequestMatcher {
    fn default() -> Self {
        Self::new(DEFAULT_TIMEOUT)
    }
}

impl RequestMatcher {
    /// A matcher whose oldest request times out after `timeout` (zero: never).
    pub fn new(timeout: Duration) -> Self {
        Self::with_clock(timeout, Arc::new(Instant::now))
    }

    pub fn with_clock(timeout: Duration, clock: Clock) -> Self {
        Self {
            pending: Vec::new(),
            last_id: 0,
            next_ticket: 0,
            ready: false,
            timeout,
            clock,
            armed: None,
            closed: None,
            detached: None,
            boundary: None,
            notified: VecDeque::new(),
            outgoing: Vec::new(),
            settled: Vec::new(),
        }
    }

    /// Requests still waiting.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn is_detached(&self) -> bool {
        self.detached.is_some()
    }

    /// The first Channel snapshot has arrived: the session is ready.
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// The newest id this session has used.
    pub fn last_id(&self) -> LocalId {
        LocalId(self.last_id)
    }

    /// Frames to write, in order.
    pub fn take_outgoing(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.outgoing)
    }

    /// Requests settled since the last call, in the order they settled.
    pub fn take_settled(&mut self) -> Vec<Settled> {
        std::mem::take(&mut self.settled)
    }

    /// When the oldest waiting request times out, if anything is timed.
    pub fn deadline(&self) -> Option<Instant> {
        self.armed.map(|(_, at)| at)
    }

    /// The name of the oldest request, once it has gone unanswered for the timeout. Answers are
    /// in request order, so only the oldest request is really awaiting the server; a later one
    /// gets its full budget once it is oldest. Reports each arming once.
    pub fn poll_timeout(&mut self, now: Instant) -> Option<&'static str> {
        let (ticket, at) = self.armed?;
        if now < at {
            return None;
        }
        self.armed = None;
        self.pending
            .first()
            .filter(|oldest| oldest.ticket == ticket)
            .map(|oldest| oldest.request)
    }

    /// Sends a request with a success answer (see the table above), settled as `Answered` with
    /// that answer, or `Failed`. Not for one that names a new id: `create` and `sync`.
    pub fn request(&mut self, message: Request) -> Result<Ticket, MatcherError> {
        self.refusal()?;
        self.check(&message)?;
        let name = message.name();
        let answer = success_answer(&message).ok_or(MatcherError::NoSuccessAnswer(name))?;
        if names_new_id(&message) {
            return Err(MatcherError::NamesNewId(name));
        }
        Ok(self.submit(message, answer, None))
    }

    /// Sends a CreateTransport, CreateSource or CreateSink around a new id from the counter, and
    /// returns its ticket and that id. A create lost with a socket is built again around another
    /// new id, so callers take the id from the answer (`transport` for a transport, `node` for a
    /// source or sink).
    pub fn create(&mut self, create: Create) -> Result<(Ticket, LocalId), MatcherError> {
        self.refusal()?;
        let id = self.new_id()?;
        let message = create.clone().into_request(id);
        let answer = success_answer(&message).expect("a create has a success answer");
        Ok((self.submit(message, answer, Some(create)), id))
    }

    /// Sends a bare Sync around a new id, settled as `Answered(Done)` once every request before
    /// it has been handled.
    pub fn sync(&mut self) -> Result<Ticket, MatcherError> {
        self.refusal()?;
        let callback = self.new_id()?;
        Ok(self.submit(Request::Sync { callback }, Answer::Done, None))
    }

    /// Sends a request without a success answer, then a Sync. Settled as `Done` on that Sync's
    /// Done, or `Failed` when an Error naming the request's object comes first. A request on a
    /// node the server has already closed is dropped there, so it settles as `Done` as well.
    pub fn request_synced(&mut self, message: Request) -> Result<Ticket, MatcherError> {
        self.refusal()?;
        self.check(&message)?;
        let name = message.name();
        if success_answer(&message).is_some() {
            return Err(MatcherError::HasAnswer(name));
        }
        let callback = self.new_id()?;
        let ticket = self.next_ticket();
        let entry = Entry {
            ticket,
            request: name,
            answer: Answer::Done,
            key: Some(callback),
            objects: error_objects(&message),
            messages: vec![message, Request::Sync { callback }],
            create: None,
            synced: true,
            failed: false,
            in_doubt: false,
            boundary: false,
        };
        self.enqueue(entry);
        Ok(ticket)
    }

    /// Writes a request and forgets it. One with a success answer has to go through `request`,
    /// or its answer would arrive with nothing waiting for it.
    pub fn notify(&mut self, message: Request) -> Result<(), MatcherError> {
        self.refusal()?;
        self.check(&message)?;
        if success_answer(&message).is_some() {
            return Err(MatcherError::HasAnswer(message.name()));
        }
        // The caller restates SetSpeaking after a resume; an old one is never resent.
        let remember = !matches!(message, Request::SetSpeaking { .. });
        if remember {
            self.notified.push_back(Notified {
                message: message.clone(),
                mark: self.last_id,
                in_doubt: false,
                doubt_until: 0,
            });
            if self.notified.len() > NOTIFIED_LIMIT {
                self.notified.pop_front();
            }
        }
        self.outgoing.push(message);
        Ok(())
    }

    /// Routes one decoded server message.
    pub fn handle(&mut self, message: &ServerMessage) -> Handled {
        if let ServerMessage::Error(error) = message {
            return if self.claim_error(error) {
                Handled::Answer
            } else {
                Handled::Event
            };
        }
        if let ServerMessage::Channel(_) = message {
            // The first one is the session becoming ready, and SetCapabilities' only sign of
            // success. Later ones follow a channel move or a resync.
            self.ready = true;
            if let Some(index) = self
                .pending
                .iter()
                .position(|e| e.answer == Answer::Channel)
            {
                let entry = self.remove(index);
                self.settle(&entry, Outcome::Answered(message.clone()));
            }
            return Handled::Event;
        }
        let Some(answer) = Answer::of(message) else {
            return Handled::Event;
        };
        let key = Answer::key(message);
        if matches!(
            answer,
            Answer::Done | Answer::Transport | Answer::Source | Answer::Sink
        ) {
            self.confirm_notified(key);
        }
        let Some(index) = self
            .pending
            .iter()
            .position(|e| e.answer == answer && e.key == key)
        else {
            let about = key.map(|key| format!(" for {key}")).unwrap_or_default();
            return Handled::Unexpected(VoiceProtocolError(format!(
                "Unexpected {}{about} with nothing waiting",
                message.name()
            )));
        };
        let entry = self.remove(index);
        if entry.boundary && self.boundary == Some(entry.ticket) {
            self.boundary = None;
            self.resend_lost();
        }
        if !entry.failed {
            let outcome = if entry.synced {
                Outcome::Done
            } else {
                Outcome::Answered(message.clone())
            };
            self.settle(&entry, outcome);
        }
        Handled::Answer
    }

    /// Settles everything in flight as `Closed(reason)` and refuses new requests: the session
    /// is over.
    pub fn close(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.closed = Some(reason.clone());
        self.detached = None;
        self.boundary = None;
        self.notified.clear();
        self.armed = None;
        for entry in std::mem::take(&mut self.pending) {
            if !entry.failed {
                self.settle(&entry, Outcome::Closed(reason.clone()));
            }
        }
    }

    /// The socket dropped but the session may be resumed. Requests still waiting stay queued,
    /// unanswered and untimed, for `resume`; new ones are refused with `reason` until then. A
    /// resume still waiting for its Done stays queued too, and the next resume's Sync takes over
    /// from it.
    pub fn detach(&mut self, reason: impl Into<String>) {
        if self.closed.is_some() {
            return;
        }
        self.detached = Some(reason.into());
        self.armed = None;
    }

    /// A Resume worked (Resumed arrived) and the outgoing frames now go to the new socket. The
    /// stream picks up after the last event we saw, so every request the server got before the
    /// drop is answered by the replay, through `handle` like any answer. What the server never
    /// got can't be told apart yet, so this sends a Sync behind the replay: the session handles
    /// requests in order, so once its Done arrives, every request sent before the drop that is
    /// still waiting was lost with the socket, and goes out again:
    ///   - a create, built again around a new id (its old one is now below ids the server has
    ///     seen, so it would be refused);
    ///   - a request settled by a Sync (and a bare Sync), with a new callback;
    ///   - ConnectTransport, RestartIce and CloseTransport, as they were. They're safe to
    ///     repeat: a duplicate is ignored or answers with an Error, which settles nothing worse
    ///     than a loss would;
    ///   - Identify and SetCapabilities can't be lost by a session that resumed (only a ready
    ///     one can), so one still waiting settles as `Lost`;
    ///   - and a notified request sent before the drop and not confirmed since, as it was.
    ///
    /// New requests are accepted again at once; they go out after the Sync, so they're never in
    /// doubt. A drop before the Done leaves everything waiting for the next resume, whose Sync
    /// takes over. The returned ticket settles as `Done` on the Done, after the resends are out;
    /// as `Superseded` if this Sync was itself lost and a newer resume's Done settled things.
    pub fn resume(&mut self) -> Result<Ticket, MatcherError> {
        if let Some(reason) = &self.closed {
            return Err(MatcherError::Closed(reason.clone()));
        }
        self.detached = None;
        for entry in &mut self.pending {
            entry.in_doubt = true;
        }
        let last_id = self.last_id;
        for sent in &mut self.notified {
            // Already in doubt from an earlier resume: still only its own socket's ids count.
            if sent.in_doubt {
                continue;
            }
            sent.in_doubt = true;
            sent.doubt_until = last_id;
        }
        let callback = self.new_id()?;
        let ticket = self.next_ticket();
        self.boundary = Some(ticket);
        self.arm_oldest();
        self.enqueue(Entry {
            ticket,
            request: "Sync",
            answer: Answer::Done,
            key: Some(callback),
            objects: Vec::new(),
            messages: vec![Request::Sync { callback }],
            create: None,
            synced: true,
            failed: false,
            in_doubt: false,
            boundary: true,
        });
        Ok(ticket)
    }

    // ─── Inside ──────────────────────────────────────────────────

    fn refusal(&self) -> Result<(), MatcherError> {
        if let Some(reason) = &self.closed {
            return Err(MatcherError::Closed(reason.clone()));
        }
        if let Some(reason) = &self.detached {
            return Err(MatcherError::Detached(reason.clone()));
        }
        Ok(())
    }

    /// Refuses what the node would refuse on the session, where no request could claim it.
    fn check(&self, message: &Request) -> Result<(), MatcherError> {
        let name = message.name();
        if needs_ready(message) && !self.ready {
            return Err(MatcherError::NotReady(name));
        }
        if let Request::SetSpeaking { flags } = message
            && !flags.is_known()
        {
            return Err(MatcherError::UnknownSpeakingFlags(flags.0));
        }
        Ok(())
    }

    /// A new LocalId, above every id this session has used. Only ever taken right before the
    /// frame that uses it goes out: the server refuses a new id that isn't above the last one it
    /// saw, and one in the range it hands out itself.
    fn new_id(&mut self) -> Result<LocalId, MatcherError> {
        let next = self.last_id + 1;
        if next >= LocalId::SERVER_MADE_MIN.0 {
            return Err(MatcherError::IdsExhausted);
        }
        self.last_id = next;
        Ok(LocalId(next))
    }

    fn next_ticket(&mut self) -> Ticket {
        self.next_ticket += 1;
        Ticket(self.next_ticket)
    }

    fn submit(&mut self, message: Request, answer: Answer, create: Option<Create>) -> Ticket {
        let ticket = self.next_ticket();
        let entry = Entry {
            ticket,
            request: message.name(),
            answer,
            key: request_key(&message),
            objects: error_objects(&message),
            messages: vec![message],
            create,
            synced: false,
            failed: false,
            in_doubt: false,
            boundary: false,
        };
        self.enqueue(entry);
        ticket
    }

    /// Queues `entry` and its frames.
    fn enqueue(&mut self, entry: Entry) {
        self.outgoing.extend(entry.messages.iter().cloned());
        self.pending.push(entry);
        if self.pending.len() == 1 {
            self.arm_oldest();
        }
    }

    fn arm_oldest(&mut self) {
        self.armed = None;
        let Some(oldest) = self.pending.first() else {
            return;
        };
        if self.timeout.is_zero() || self.detached.is_some() {
            return;
        }
        self.armed = Some((oldest.ticket, (self.clock)() + self.timeout));
    }

    fn remove(&mut self, index: usize) -> Entry {
        let entry = self.pending.remove(index);
        if index == 0 {
            self.arm_oldest();
        }
        entry
    }

    fn settle(&mut self, entry: &Entry, outcome: Outcome) {
        self.settled.push(Settled {
            ticket: entry.ticket,
            request: entry.request,
            outcome,
        });
    }

    /// Everything notified before the request that named `id` has arrived.
    fn confirm_notified(&mut self, id: Option<LocalId>) {
        let Some(LocalId(id)) = id else {
            return;
        };
        self.notified
            .retain(|sent| !(sent.mark < id && (!sent.in_doubt || id <= sent.doubt_until)));
    }

    /// An Error goes to the oldest waiting request whose object it names. Errors come in request
    /// order, so that is the request it answers, unless a notified request on the same object,
    /// sent earlier, failed too. False when no request claims it.
    fn claim_error(&mut self, error: &RequestError) -> bool {
        let Some(index) = self
            .pending
            .iter()
            .position(|e| !e.failed && e.objects.contains(&error.object))
        else {
            return false;
        };
        let request = self.pending[index].request;
        let outcome = Outcome::Failed(VoiceRequestError {
            request,
            error: error.clone(),
        });
        if self.pending[index].answer == Answer::Done {
            self.pending[index].failed = true;
            let ticket = self.pending[index].ticket;
            self.settled.push(Settled {
                ticket,
                request,
                outcome,
            });
        } else {
            let entry = self.remove(index);
            self.settle(&entry, outcome);
        }
        true
    }

    /// The newest resume's Done: what is still in doubt never reached the server.
    fn resend_lost(&mut self) {
        let any_lost = self.pending.iter().any(|e| e.in_doubt);
        let any_notified = self.notified.iter().any(|sent| sent.in_doubt);
        if !any_lost && !any_notified {
            return;
        }
        let (lost, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|e| e.in_doubt);
        self.pending = kept;
        let (lost_notified, kept_notified): (VecDeque<Notified>, VecDeque<Notified>) =
            std::mem::take(&mut self.notified)
                .into_iter()
                .partition(|sent| sent.in_doubt);
        self.notified = kept_notified;

        let mut resend = Vec::new();
        for mut entry in lost {
            entry.in_doubt = false;
            if entry.boundary {
                // An older resume's Sync, lost with its socket. This Done covers it.
                self.settle(&entry, Outcome::Superseded);
            } else if entry.failed {
                // Its Error arrived and only its Sync was lost: nothing to account for.
            } else if let Some(create) = entry.create.clone() {
                let id = match self.new_id() {
                    Ok(id) => id,
                    Err(error) => {
                        let lost = VoiceProtocolError(format!(
                            "{} was lost and can't be sent again: {error}",
                            entry.request
                        ));
                        self.settle(&entry, Outcome::Lost(lost));
                        continue;
                    }
                };
                let message = create.into_request(id);
                entry.key = request_key(&message);
                entry.objects = error_objects(&message);
                entry.messages = vec![message.clone()];
                resend.push(message);
                self.pending.push(entry);
            } else if entry.answer == Answer::Done {
                let callback = match self.new_id() {
                    Ok(id) => id,
                    Err(error) => {
                        let lost = VoiceProtocolError(format!(
                            "{} was lost and can't be sent again: {error}",
                            entry.request
                        ));
                        self.settle(&entry, Outcome::Lost(lost));
                        continue;
                    }
                };
                entry.key = Some(callback);
                let sync = Request::Sync { callback };
                entry.messages = if entry.request == "Sync" {
                    vec![sync]
                } else {
                    vec![entry.messages[0].clone(), sync]
                };
                resend.extend(entry.messages.iter().cloned());
                self.pending.push(entry);
            } else if matches!(
                entry.answer,
                Answer::TransportConnected | Answer::IceRestarted | Answer::TransportClosed
            ) {
                resend.extend(entry.messages.iter().cloned());
                self.pending.push(entry);
            } else {
                let lost = VoiceProtocolError(format!(
                    "{} was lost and can't be sent again",
                    entry.request
                ));
                self.settle(&entry, Outcome::Lost(lost));
            }
        }
        for mut sent in lost_notified {
            sent.in_doubt = false;
            sent.mark = self.last_id;
            resend.push(sent.message.clone());
            self.notified.push_back(sent);
        }
        self.arm_oldest();
        self.outgoing.extend(resend);
    }
}
