// A session across its sockets, against an in-process voice node: the node's handshake, its hold
// of a dropped session, its replay and its refusals, as pylon-voice's signal.rs and pylon-sfu's
// session outbox do them, with a clock the test moves. The client is the library's pieces as a
// client puts them together: the matcher, `Resumable`, `Recovery` and `plan`.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use pylon_voice_signal::{
    Attempt, Create, Direction, GroupRequest, Handled, LocalId, Loss, Next, Outcome, Plan,
    Recovery, Request, RequestMatcher, Resumable, ServerMessage, Snowflake, Ticket, Verdict,
    decode_frame,
    life::{GIVE_UP_AFTER, HELD_FOR, HELD_MAX_DELAY, MAX_DELAY, NODE_RESUME_GRACE},
};
use serde_json::{Value, json};

// ─── The node ────────────────────────────────────────────────────

/// What the node does with a socket's frames, as far as these tests need it.
struct NodeSession {
    id: u64,
    token: String,
    /// The outbox: every update with its seq, kept for a replay.
    window: Vec<(u64, Value)>,
    seq: u64,
    ready: bool,
    newest_id: u32,
    /// The socket carrying it, if any.
    socket: Option<usize>,
    /// While held: when the hold runs out.
    held_until: Option<Instant>,
    ended: bool,
}

#[derive(Default)]
struct Socket {
    session: Option<u64>,
    identified: bool,
    /// Frames for the client, in order.
    out: VecDeque<String>,
    /// The node closed it, with this code.
    closed: Option<u16>,
    /// The node stopped reading it (the cut came before the frames reached it).
    deaf: bool,
}

struct Node {
    now: Instant,
    sessions: HashMap<u64, NodeSession>,
    sockets: Vec<Socket>,
    tickets: Vec<String>,
    next_session: u64,
    tokens: u64,
}

impl Node {
    fn new(now: Instant) -> Self {
        Self {
            now,
            sessions: HashMap::new(),
            sockets: Vec::new(),
            tickets: vec!["t1".into(), "t2".into(), "t3".into()],
            next_session: 500,
            tokens: 0,
        }
    }

    fn open(&mut self) -> usize {
        self.sockets.push(Socket::default());
        self.sockets.len() - 1
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("token-{}", self.tokens)
    }

    fn handshake(&mut self, socket: usize, ev: Value) {
        self.sockets[socket]
            .out
            .push_back(json!({ "ev": ev }).to_string());
    }

    fn update(&mut self, session: u64, ev: Value) {
        let entry = self.sessions.get_mut(&session).unwrap();
        entry.seq += 1;
        let seq = entry.seq;
        entry.window.push((seq, ev.clone()));
        if let Some(socket) = entry.socket {
            self.sockets[socket]
                .out
                .push_back(json!({ "seq": seq, "ev": ev }).to_string());
        }
    }

    fn close(&mut self, socket: usize, code: u16) {
        self.sockets[socket].closed = Some(code);
        if let Some(session) = self.sockets[socket].session.take()
            && let Some(entry) = self.sessions.get_mut(&session)
            && entry.socket == Some(socket)
        {
            entry.ended = true;
            entry.socket = None;
        }
    }

    /// The socket's connection went without a close: a ready session is held for a resume.
    fn dropped(&mut self, socket: usize) {
        if let Some(session) = self.sockets[socket].session.take() {
            let now = self.now;
            let entry = self.sessions.get_mut(&session).unwrap();
            entry.socket = None;
            if entry.ready {
                entry.held_until = Some(now + NODE_RESUME_GRACE);
            } else {
                entry.ended = true;
            }
        }
    }

    /// Runs the hold timers: a session not taken up in time ends.
    fn tick(&mut self) {
        for entry in self.sessions.values_mut() {
            if entry.held_until.is_some_and(|until| self.now >= until) {
                entry.held_until = None;
                entry.ended = true;
            }
        }
    }

    fn receive(&mut self, socket: usize, text: &str) {
        if self.sockets[socket].deaf || self.sockets[socket].closed.is_some() {
            return;
        }
        self.tick();
        let frame: Value = serde_json::from_str(text).unwrap();
        let (name, body) = match &frame {
            Value::Object(map) => {
                let (name, body) = map.iter().next().unwrap();
                (name.clone(), body.clone())
            }
            _ => panic!("a request is an object"),
        };
        if !self.sockets[socket].identified {
            self.sockets[socket].identified = true;
            match name.as_str() {
                "Identify" => {
                    let ticket = body["ticket"].as_str().unwrap().to_owned();
                    let Some(at) = self.tickets.iter().position(|t| *t == ticket) else {
                        return self.close(socket, 4003);
                    };
                    self.tickets.remove(at);
                    self.next_session += 1;
                    let id = self.next_session;
                    let token = self.token();
                    self.sessions.insert(
                        id,
                        NodeSession {
                            id,
                            token: token.clone(),
                            window: Vec::new(),
                            seq: 0,
                            ready: false,
                            newest_id: 0,
                            socket: Some(socket),
                            held_until: None,
                            ended: false,
                        },
                    );
                    self.sockets[socket].session = Some(id);
                    self.handshake(
                        socket,
                        json!({ "Session": { "id": id.to_string(), "resume_token": token } }),
                    );
                    self.update(
                        id,
                        json!({ "RoutingParams": { "router_capabilities": { "codecs": [] } } }),
                    );
                }
                "Resume" => {
                    let id: u64 = body["session"].as_str().unwrap().parse().unwrap();
                    let last_seq = body["last_seq"].as_u64().unwrap();
                    let fits = self.sessions.get(&id).is_some_and(|entry| {
                        !entry.ended
                            && entry.held_until.is_some()
                            && entry.token == body["resume_token"].as_str().unwrap()
                    });
                    if !fits {
                        return self.close(socket, 4003);
                    }
                    let token = self.token();
                    let entry = self.sessions.get_mut(&id).unwrap();
                    entry.token = token.clone();
                    entry.held_until = None;
                    entry.socket = Some(socket);
                    let replay: Vec<(u64, Value)> = entry
                        .window
                        .iter()
                        .filter(|(seq, _)| *seq > last_seq)
                        .cloned()
                        .collect();
                    self.sockets[socket].session = Some(id);
                    self.handshake(socket, json!({ "Resumed": { "resume_token": token } }));
                    for (seq, ev) in replay {
                        self.sockets[socket]
                            .out
                            .push_back(json!({ "seq": seq, "ev": ev }).to_string());
                    }
                }
                _ => self.close(socket, 4001),
            }
            return;
        }
        let Some(id) = self.sockets[socket].session else {
            return;
        };
        let new_id = ["new_transport", "new_node", "callback"]
            .iter()
            .find_map(|key| body.get(*key).and_then(Value::as_u64))
            .map(|id| id as u32);
        if let Some(new_id) = new_id {
            let entry = self.sessions.get_mut(&id).unwrap();
            if new_id <= entry.newest_id {
                return self.update(
                    id,
                    json!({ "Error": { "object": "Session", "code": "InvalidArgument", "message": "new id must be above every earlier id" } }),
                );
            }
            entry.newest_id = new_id;
        }
        match name.as_str() {
            "SetCapabilities" => {
                self.sessions.get_mut(&id).unwrap().ready = true;
                self.update(
                    id,
                    json!({ "Channel": { "channel_id": "383686472366030848", "clients": [], "sources": [], "speakers": [] } }),
                );
            }
            "Sync" => self.update(id, json!({ "Done": { "callback": body["callback"] } })),
            "CreateTransport" => self.update(
                id,
                json!({ "Transport": { "transport": body["new_transport"], "parameters": { "id": "t" } } }),
            ),
            "ConnectTransport" => self.update(
                id,
                json!({ "TransportConnected": { "transport": body["transport"] } }),
            ),
            "Group" | "SetSpeaking" | "Close" | "ConfigureSink" => {}
            other => panic!("the fake node does not take {other}"),
        }
    }

    /// Another member joins: an event for every session.
    fn joined(&mut self, client: &str) {
        let ids: Vec<u64> = self
            .sessions
            .values()
            .filter(|s| !s.ended)
            .map(|s| s.id)
            .collect();
        for id in ids {
            self.update(id, json!({ "ClientsJoined": { "clients": [client] } }));
        }
    }
}

// ─── The client ──────────────────────────────────────────────────

/// The library's pieces as a client holds them for one session, and its socket.
struct Client {
    matcher: RequestMatcher,
    life: Resumable,
    socket: Option<usize>,
    settled: HashMap<Ticket, Outcome>,
    events: Vec<String>,
    resumed: u32,
    started: Vec<Snowflake>,
}

impl Client {
    fn new() -> Self {
        Self {
            matcher: RequestMatcher::default(),
            life: Resumable::new(),
            socket: None,
            settled: HashMap::new(),
            events: Vec::new(),
            resumed: 0,
            started: Vec::new(),
        }
    }

    /// Writes what the matcher queued to the node.
    fn flush(&mut self, node: &mut Node) {
        let Some(socket) = self.socket else {
            return;
        };
        for request in self.matcher.take_outgoing() {
            node.receive(socket, &request.to_json());
        }
    }

    /// Reads everything the node sent. `Err` with the loss when the stream can't be trusted or
    /// the node closed the socket.
    fn read(&mut self, node: &mut Node) -> Result<(), Loss> {
        let Some(socket) = self.socket else {
            return Ok(());
        };
        while let Some(text) = node.sockets[socket].out.pop_front() {
            let frame = decode_frame(&text).map_err(|_| Loss::Untrusted)?;
            match self
                .life
                .frame(&frame, &mut self.matcher)
                .map_err(|_| Loss::Untrusted)?
            {
                Verdict::Started(id) => self.started.push(id),
                Verdict::Resumed | Verdict::Duplicate => {}
                Verdict::Message => match self.matcher.handle(&frame.message) {
                    Handled::Unexpected(_) => return Err(Loss::Untrusted),
                    Handled::Event => {
                        if let ServerMessage::Error(error) = &frame.message
                            && error.object == pylon_voice_signal::ErrorObject::Session
                        {
                            return Err(Loss::Untrusted);
                        }
                        self.events.push(frame.message.name().to_owned());
                    }
                    Handled::Answer => {}
                },
            }
            for settled in self.matcher.take_settled() {
                if self.life.settled(&settled) {
                    self.resumed += 1;
                }
                self.settled.insert(settled.ticket, settled.outcome);
            }
            self.flush(node);
        }
        if let Some(code) = node.sockets[socket].closed {
            self.socket = None;
            return Err(Loss::Closed(Some(code)));
        }
        Ok(())
    }

    /// Opens a socket and identifies with `ticket`, then takes the session to ready.
    fn identify(&mut self, node: &mut Node, ticket: &str) -> Result<(), Loss> {
        self.socket = Some(node.open());
        let identify = self
            .matcher
            .request(Request::Identify {
                ticket: ticket.into(),
            })
            .unwrap();
        self.flush(node);
        self.read(node)?;
        assert!(matches!(
            self.settled.get(&identify),
            Some(Outcome::Answered(ServerMessage::RoutingParams { .. }))
        ));
        self.matcher
            .request(Request::SetCapabilities {
                capabilities: json!({}),
                e2ee_formats: vec![1],
            })
            .unwrap();
        self.flush(node);
        self.read(node)?;
        assert!(self.matcher.is_ready());
        Ok(())
    }

    /// The socket's connection is cut: neither side gets what was still under way.
    fn cut(&mut self, node: &mut Node) {
        let socket = self.socket.take().unwrap();
        node.sockets[socket].deaf = true;
        node.dropped(socket);
        self.life.detach(&mut self.matcher, "connection lost");
    }

    /// A new socket for the detached session: Resume, then the replay.
    fn resume(&mut self, node: &mut Node) -> Result<(), Loss> {
        self.socket = Some(node.open());
        let resume = self.life.resume_request().expect("a session to resume");
        node.receive(self.socket.unwrap(), &resume.to_json());
        self.read(node)
    }

    fn outcome(&self, ticket: Ticket) -> Option<&Outcome> {
        self.settled.get(&ticket)
    }
}

fn create_transport(client: &mut Client) -> Ticket {
    client
        .matcher
        .create(Create::Transport {
            direction: Direction::Receive,
        })
        .unwrap()
        .0
}

// ─── Resume ──────────────────────────────────────────────────────

#[test]
fn a_dropped_socket_is_resumed_within_the_hold_and_what_was_in_flight_is_settled() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    let mut recovery = Recovery::new();
    client.identify(&mut node, "t1").unwrap();
    recovery.recovered();
    let session = client.started[0].clone();

    // One request reaches the node before the cut, its answer does not reach us; one is queued
    // but never reaches the node.
    let arrived = create_transport(&mut client);
    client.flush(&mut node);
    let socket = client.socket.unwrap();
    node.sockets[socket].out.clear();
    let lost = client
        .matcher
        .request_synced(Request::Group(GroupRequest::Ready { epoch: 3 }))
        .unwrap();
    client.cut(&mut node);
    // While the session is held, the channel goes on.
    node.joined("777");

    let now = start + Duration::from_secs(1);
    node.now = now;
    let plan = pylon_voice_signal::life::plan(&Loss::Closed(None), client.life.can_resume());
    assert_eq!(plan, Plan::Resume);
    let Next::At(at, Attempt::Resume) = recovery.schedule(now, Attempt::Resume, false, 1.0) else {
        panic!("a resume is scheduled");
    };
    assert_eq!(at, now + Duration::from_secs(1));
    node.now = at;
    client.resume(&mut node).unwrap();

    // The same session, the replay applied, the in-flight requests settled: the one the node
    // got by its replayed answer, the lost one by going out again behind the resume's Sync.
    assert_eq!(client.resumed, 1);
    assert_eq!(client.life.id(), Some(&session));
    assert!(client.events.contains(&"ClientsJoined".to_owned()));
    assert!(matches!(
        client.outcome(arrived),
        Some(Outcome::Answered(ServerMessage::Transport { .. }))
    ));
    assert_eq!(client.outcome(lost), Some(&Outcome::Done));
    assert!(client.matcher.is_empty());
    recovery.recovered();
    assert_eq!(recovery.attempts(), 0);

    // A second cut resumes with the rotated token.
    client.cut(&mut node);
    client.resume(&mut node).unwrap();
    assert_eq!(client.resumed, 2);
}

#[test]
fn a_resume_after_the_hold_is_refused_and_a_fresh_session_follows_at_once() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    let mut recovery = Recovery::new();
    client.identify(&mut node, "t1").unwrap();
    recovery.recovered();
    let first = client.started[0].clone();
    client.cut(&mut node);
    recovery.lost(start);

    // The node's hold ran out just before our own count of it did: the Resume is refused.
    let now = start + NODE_RESUME_GRACE + Duration::from_millis(500);
    node.now = now;
    assert_eq!(recovery.attempt_kind(now, Attempt::Resume), Attempt::Resume);
    let refused = client.resume(&mut node).unwrap_err();
    assert_eq!(refused, Loss::Closed(Some(4003)));
    let plan = pylon_voice_signal::life::plan(&refused, client.life.can_resume());
    assert_eq!(plan, Plan::Fresh);
    let Next::At(at, Attempt::Fresh) = recovery.schedule(now, Attempt::Fresh, true, 0.3) else {
        panic!("a fresh session is scheduled");
    };
    assert_eq!(at, now, "a refused resume is followed at once");

    // Everything of the old session settles; a new one starts on a new ticket.
    client.matcher.close("the session is over");
    let mut fresh = Client::new();
    fresh.identify(&mut node, "t2").unwrap();
    assert_ne!(fresh.started[0], first);
    recovery.recovered();
}

#[test]
fn once_the_hold_has_certainly_run_out_no_resume_is_tried() {
    let start = Instant::now();
    let mut recovery = Recovery::new();
    recovery.recovered();
    recovery.lost(start);
    let late = start + HELD_FOR;
    assert_eq!(recovery.attempt_kind(late, Attempt::Resume), Attempt::Fresh);
    let Next::At(_, kind) = recovery.schedule(late, Attempt::Resume, false, 0.0) else {
        panic!("an attempt is scheduled");
    };
    assert_eq!(kind, Attempt::Fresh);
    // A resume scheduled before then never waits past it.
    let mut recovery = Recovery::new();
    recovery.recovered();
    recovery.lost(start);
    for _ in 0..4 {
        recovery.schedule(start, Attempt::Resume, false, 1.0);
    }
    let near = start + HELD_FOR - Duration::from_secs(1);
    let Next::At(at, Attempt::Resume) = recovery.schedule(near, Attempt::Resume, false, 1.0) else {
        panic!("a resume is scheduled");
    };
    assert_eq!(at, start + HELD_FOR);
}

#[test]
fn a_close_the_node_sends_to_stop_us_is_not_reconnected() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    client.identify(&mut node, "t1").unwrap();
    // Another socket took the session over.
    node.close(client.socket.unwrap(), 4004);
    let loss = client.read(&mut node).unwrap_err();
    assert_eq!(loss, Loss::Closed(Some(4004)));
    assert_eq!(
        pylon_voice_signal::life::plan(&loss, client.life.can_resume()),
        Plan::Stop { leave: false }
    );
    // Kicked: the same.
    assert_eq!(
        pylon_voice_signal::life::plan(&Loss::Closed(Some(4006)), true),
        Plan::Stop { leave: false }
    );
    // An update required.
    assert_eq!(
        pylon_voice_signal::life::plan(&Loss::Closed(Some(4000)), true),
        Plan::Update
    );
}

#[test]
fn every_loss_has_its_plan() {
    use pylon_voice_signal::life::plan;
    // A drop without a code, silence, a socket that can't be opened, a first timeout: resume
    // what the node holds, else a new session.
    for loss in [
        Loss::Closed(None),
        Loss::Closed(Some(1006)),
        Loss::Silent,
        Loss::Unreachable,
        Loss::RequestTimeout { again: false },
    ] {
        assert_eq!(plan(&loss, true), Plan::Resume, "{loss:?}");
        assert_eq!(plan(&loss, false), Plan::Fresh, "{loss:?}");
    }
    // Every coded close the node sends ends the session.
    for code in [1001, 4001, 4002, 4003, 4008, 4009, 4010, 4011] {
        assert_eq!(plan(&Loss::Closed(Some(code)), true), Plan::Fresh, "{code}");
    }
    for loss in [
        Loss::RequestTimeout { again: true },
        Loss::Untrusted,
        Loss::Broken,
    ] {
        assert_eq!(plan(&loss, true), Plan::Fresh, "{loss:?}");
    }
}

#[test]
fn a_request_that_times_out_again_after_a_resume_ends_the_session() {
    let mut life = Resumable::new();
    assert_eq!(
        life.timed_out("CreateSink"),
        Loss::RequestTimeout { again: false }
    );
    assert_eq!(
        life.timed_out("CreateSink"),
        Loss::RequestTimeout { again: true }
    );
    assert_eq!(
        life.timed_out("ConnectTransport"),
        Loss::RequestTimeout { again: false }
    );
}

#[test]
fn a_timeout_after_a_resume_that_helped_is_a_first_again() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    client.identify(&mut node, "t1").unwrap();
    // CreateTransport reaches the node; its answer is lost, and it times out.
    let first = create_transport(&mut client);
    client.flush(&mut node);
    let socket = client.socket.unwrap();
    node.sockets[socket].out.clear();
    assert_eq!(
        client.life.timed_out("CreateTransport"),
        Loss::RequestTimeout { again: false }
    );
    // The resume helps: the replay answers it, and the resume completes.
    client.cut(&mut node);
    client.resume(&mut node).unwrap();
    assert_eq!(client.resumed, 1);
    assert!(client.outcome(first).is_some());
    // Much later another CreateTransport goes unanswered: a first timeout, resumed again.
    assert_eq!(
        client.life.timed_out("CreateTransport"),
        Loss::RequestTimeout { again: false }
    );
    // Timed out again before a resume completed and it settled: the resume did not help.
    assert_eq!(
        client.life.timed_out("CreateTransport"),
        Loss::RequestTimeout { again: true }
    );
}

#[test]
fn a_timeout_stays_counted_until_both_a_resume_completed_and_its_request_settled() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    client.identify(&mut node, "t1").unwrap();
    // The answer to another request comes in after the timeout: not the one that timed out.
    assert_eq!(
        client.life.timed_out("ConnectTransport"),
        Loss::RequestTimeout { again: false }
    );
    let other = create_transport(&mut client);
    client.flush(&mut node);
    client.read(&mut node).unwrap();
    assert!(client.outcome(other).is_some());
    assert_eq!(
        client.life.timed_out("ConnectTransport"),
        Loss::RequestTimeout { again: true }
    );
    // A resume that completes while the request that timed out has not settled since: still the
    // same timeout.
    client.cut(&mut node);
    client.resume(&mut node).unwrap();
    assert_eq!(client.resumed, 1);
    assert_eq!(
        client.life.timed_out("ConnectTransport"),
        Loss::RequestTimeout { again: true }
    );
}

#[test]
fn a_timeout_stays_counted_when_the_request_that_timed_out_settles_with_no_resume() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    client.identify(&mut node, "t1").unwrap();
    // Sent, answered late: the answer that comes after the timeout settles the request itself.
    let late = create_transport(&mut client);
    client.flush(&mut node);
    let socket = client.socket.unwrap();
    let answer = std::mem::take(&mut node.sockets[socket].out);
    assert_eq!(
        client.life.timed_out("CreateTransport"),
        Loss::RequestTimeout { again: false }
    );
    node.sockets[socket].out = answer;
    client.read(&mut node).unwrap();
    assert!(client.outcome(late).is_some());
    assert_eq!(client.resumed, 0);
    // No resume has helped: the next timeout of that request is the second.
    assert_eq!(
        client.life.timed_out("CreateTransport"),
        Loss::RequestTimeout { again: true }
    );
}

#[test]
fn a_timeout_is_cleared_when_the_resume_completes_first_and_a_request_of_that_name_settles_after() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    client.identify(&mut node, "t1").unwrap();
    // A request times out with nothing of its name in flight to settle in the resume: the resume
    // completes first, and a request of that name settles only afterwards.
    assert_eq!(
        client.life.timed_out("CreateTransport"),
        Loss::RequestTimeout { again: false }
    );
    client.cut(&mut node);
    client.resume(&mut node).unwrap();
    assert_eq!(client.resumed, 1);
    let after = create_transport(&mut client);
    client.flush(&mut node);
    client.read(&mut node).unwrap();
    assert!(client.outcome(after).is_some());
    // Both have happened: a timeout of that request is a first again.
    assert_eq!(
        client.life.timed_out("CreateTransport"),
        Loss::RequestTimeout { again: false }
    );
}

#[test]
fn a_dead_media_path_starts_the_outages_clock_but_not_the_nodes_hold() {
    let start = Instant::now();
    let mut recovery = Recovery::new();
    recovery.recovered();
    recovery.impaired(start);
    assert_eq!(recovery.give_up_at(), Some(start + GIVE_UP_AFTER));
    // Long after the death the socket drops: the node holds the session from the drop.
    let drop = start + Duration::from_secs(30);
    assert!(recovery.held_at(drop));
    recovery.lost(drop);
    assert!(recovery.held_at(drop + HELD_FOR - Duration::from_millis(1)));
    assert!(!recovery.held_at(drop + HELD_FOR));
    assert_eq!(recovery.give_up_at(), Some(start + GIVE_UP_AFTER));
    // A socket carries a session again while the media is still out: the hold is over, the
    // outage is not.
    recovery.attached();
    assert!(recovery.held_at(drop + Duration::from_secs(100)));
    assert_eq!(recovery.since(), Some(start));
    recovery.recovered();
    assert_eq!(recovery.give_up_at(), None);
}

#[test]
fn frames_out_of_the_handshakes_order_are_not_trusted() {
    let mut matcher = RequestMatcher::default();
    let mut life = Resumable::new();
    let frame = |text: Value| decode_frame(&text.to_string()).unwrap();
    // Resumed on a socket that sent Identify.
    assert!(
        life.frame(
            &frame(json!({ "ev": { "Resumed": { "resume_token": "x" } } })),
            &mut matcher
        )
        .is_err()
    );
    let mut life = Resumable::new();
    life.frame(
        &frame(json!({ "ev": { "Session": { "id": "9", "resume_token": "x" } } })),
        &mut matcher,
    )
    .unwrap();
    assert!(life.can_resume());
    // A second Session.
    assert!(
        life.frame(
            &frame(json!({ "ev": { "Session": { "id": "9", "resume_token": "y" } } })),
            &mut matcher
        )
        .is_err()
    );
    // An event before Resumed on a resuming socket.
    life.detach(&mut matcher, "gone");
    let resume = life.resume_request().unwrap();
    assert!(matches!(resume, Request::Resume { last_seq: 0, .. }));
    assert!(
        life.frame(
            &frame(json!({ "seq": 4, "ev": { "ClientsJoined": { "clients": [] } } })),
            &mut matcher
        )
        .is_err()
    );
    // The resume token is never shown.
    assert!(!format!("{life:?}").contains("\"x\""));
    assert!(format!("{life:?}").contains("hidden"));
}

#[test]
fn a_replay_overlapping_what_came_before_the_drop_is_skipped() {
    let mut matcher = RequestMatcher::default();
    let mut life = Resumable::new();
    let frame = |text: Value| decode_frame(&text.to_string()).unwrap();
    life.frame(
        &frame(json!({ "ev": { "Session": { "id": "9", "resume_token": "x" } } })),
        &mut matcher,
    )
    .unwrap();
    let joined = json!({ "seq": 5, "ev": { "ClientsJoined": { "clients": ["1"] } } });
    assert_eq!(
        life.frame(&frame(joined.clone()), &mut matcher),
        Ok(Verdict::Message)
    );
    life.detach(&mut matcher, "gone");
    assert!(matches!(
        life.resume_request(),
        Some(Request::Resume { last_seq: 5, .. })
    ));
    assert_eq!(
        life.frame(
            &frame(json!({ "ev": { "Resumed": { "resume_token": "y" } } })),
            &mut matcher
        ),
        Ok(Verdict::Resumed)
    );
    assert_eq!(
        life.frame(&frame(joined), &mut matcher),
        Ok(Verdict::Duplicate)
    );
    // The Resume after this one carries the rotated token.
    life.detach(&mut matcher, "gone again");
    let Some(Request::Resume { resume_token, .. }) = life.resume_request() else {
        panic!("a resume");
    };
    assert_eq!(resume_token, "y");
}

#[test]
fn a_new_id_the_node_refuses_on_the_session_is_claimed_by_nothing_and_ends_the_session() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    client.identify(&mut node, "t1").unwrap();
    // The node believes it saw a higher id than this client sent: a disagreement about the
    // session no request can claim.
    let id = client.started[0].as_u64().unwrap();
    node.sessions.get_mut(&id).unwrap().newest_id = 1000;
    let refused = create_transport(&mut client);
    client.flush(&mut node);
    assert_eq!(client.read(&mut node), Err(Loss::Untrusted));
    assert_eq!(
        pylon_voice_signal::life::plan(&Loss::Untrusted, true),
        Plan::Fresh
    );
    // Ending the session settles the create: nothing waits on it.
    client.matcher.close("a new session");
    assert!(client.outcome(refused).is_none());
    let settled = client.matcher.take_settled();
    assert!(
        settled
            .iter()
            .any(|s| s.ticket == refused && matches!(s.outcome, Outcome::Closed(_)))
    );
}

// ─── Timing ──────────────────────────────────────────────────────

/// Every attempt of an outage the network never comes back from, at the jitter given.
fn schedule_until_given_up(jitter: f64) -> Vec<(Duration, Attempt)> {
    let start = Instant::now();
    let mut recovery = Recovery::new();
    recovery.recovered();
    let mut now = start;
    let mut attempts = Vec::new();
    loop {
        match recovery.schedule(now, Attempt::Resume, false, jitter) {
            Next::At(at, kind) => {
                assert!(at >= now);
                attempts.push((at - start, kind));
                // The attempt fails at once.
                now = at;
            }
            Next::GiveUp => return attempts,
        }
    }
}

#[test]
fn attempts_are_dense_while_the_node_holds_the_session_and_none_comes_after_the_give_up() {
    let secs = |s: f64| Duration::from_secs_f64(s);
    for jitter in [0.0, 0.5, 1.0] {
        let attempts = schedule_until_given_up(jitter);
        let mut previous = Duration::ZERO;
        for (at, kind) in &attempts {
            let gap = *at - previous;
            if *at <= HELD_FOR {
                assert_eq!(*kind, Attempt::Resume, "{at:?}");
                assert!(gap <= HELD_MAX_DELAY, "{gap:?} at {at:?}");
            } else {
                assert_eq!(*kind, Attempt::Fresh, "{at:?}");
                assert!(gap <= MAX_DELAY, "{gap:?} at {at:?}");
            }
            assert!(*at <= GIVE_UP_AFTER - secs(1.0), "{at:?}");
            previous = *at;
        }
        // An attempt lands at the very end of the hold, and the last just before the give-up.
        assert!(attempts.iter().any(|(at, _)| *at == HELD_FOR));
        assert_eq!(attempts.last().unwrap().0, GIVE_UP_AFTER - secs(1.0));
    }
    // With the most jitter: 1, 2, 4, 4, 4, 4, then the end of the hold at 22 s, then Fresh.
    let attempts = schedule_until_given_up(1.0);
    let times: Vec<f64> = attempts.iter().map(|(at, _)| at.as_secs_f64()).collect();
    assert_eq!(&times[..7], &[1.0, 3.0, 7.0, 11.0, 15.0, 19.0, 22.0]);
}

#[test]
fn once_the_hold_has_run_out_a_new_session_is_tried_from_the_first_delay_again() {
    // The resumes used up the node's hold at 22 s. The session is gone there, and a new one must
    // not wait out the delay the failed resumes grew to: it would be tried once, a second before
    // the give-up, and a network that came back at 24 s would stay silent for 15 s more.
    let fresh: Vec<f64> = schedule_until_given_up(1.0)
        .iter()
        .filter(|(_, kind)| *kind == Attempt::Fresh)
        .map(|(at, _)| at.as_secs_f64())
        .collect();
    assert_eq!(fresh, [23.0, 25.0, 29.0, 37.0, 39.0]);
}
#[test]
fn fresh_attempts_inside_the_hold_back_off_past_four_seconds_while_resumes_stay_capped_at_four() {
    let secs = Duration::from_secs;
    let start = Instant::now();
    // Successive attempts of each kind at the most jitter, each failing at once, all inside the
    // node's hold (and the give-up of 40 s): the gaps are the backoff's exact figures.
    let gaps = |plan: Attempt, count: usize| {
        let mut recovery = Recovery::new();
        recovery.recovered();
        let mut now = start;
        let mut gaps = Vec::new();
        for _ in 0..count {
            let Next::At(at, kind) = recovery.schedule(now, plan, false, 1.0) else {
                panic!("an attempt is scheduled");
            };
            assert_eq!(kind, plan);
            gaps.push(at - now);
            now = at;
        }
        gaps
    };
    // A fresh session gains nothing from being tried sooner: 1, 2, 4, 8, 16.
    assert_eq!(
        gaps(Attempt::Fresh, 5),
        [secs(1), secs(2), secs(4), secs(8), secs(16)]
    );
    // A resume has to land inside the hold: 1, 2, 4, then held at 4 (until the hold ends).
    assert_eq!(
        gaps(Attempt::Resume, 5),
        [secs(1), secs(2), secs(4), secs(4), secs(4)]
    );
}

#[test]
fn the_backoff_starts_over_after_a_success() {
    let start = Instant::now();
    let mut recovery = Recovery::new();
    recovery.recovered();
    for _ in 0..3 {
        recovery.schedule(start, Attempt::Resume, false, 1.0);
    }
    assert_eq!(recovery.attempts(), 3);
    recovery.recovered();
    assert_eq!(recovery.since(), None);
    let later = start + Duration::from_secs(100);
    assert_eq!(
        recovery.schedule(later, Attempt::Resume, false, 1.0),
        Next::At(later + Duration::from_secs(1), Attempt::Resume)
    );
    // The give-up counts from this outage's own start.
    assert_eq!(recovery.give_up_at(), Some(later + GIVE_UP_AFTER));
}

#[test]
fn a_first_join_gets_three_attempts_and_no_give_up_deadline() {
    let start = Instant::now();
    let mut recovery = Recovery::new();
    assert!(matches!(
        recovery.schedule(start, Attempt::Fresh, false, 0.0),
        Next::At(_, Attempt::Fresh)
    ));
    assert!(matches!(
        recovery.schedule(start, Attempt::Fresh, false, 0.0),
        Next::At(_, Attempt::Fresh)
    ));
    assert_eq!(
        recovery.schedule(start, Attempt::Fresh, false, 0.0),
        Next::GiveUp
    );
    assert_eq!(recovery.give_up_at(), None);
}

#[test]
fn a_shorter_give_up_for_tests_is_honoured() {
    let start = Instant::now();
    let mut recovery = Recovery::with_give_up(Duration::from_secs(5));
    recovery.recovered();
    let Next::At(at, _) = recovery.schedule(start, Attempt::Resume, false, 1.0) else {
        panic!("an attempt");
    };
    assert_eq!(at, start + Duration::from_secs(1));
    assert_eq!(
        recovery.schedule(start + Duration::from_secs(4), Attempt::Resume, false, 1.0),
        Next::GiveUp
    );
}

#[test]
fn ids_after_a_resume_stay_above_every_id_the_node_saw() {
    let start = Instant::now();
    let mut node = Node::new(start);
    let mut client = Client::new();
    client.identify(&mut node, "t1").unwrap();
    let before = create_transport(&mut client);
    client.flush(&mut node);
    client.read(&mut node).unwrap();
    assert!(client.outcome(before).is_some());
    client.cut(&mut node);
    client.resume(&mut node).unwrap();
    let after = create_transport(&mut client);
    client.flush(&mut node);
    client.read(&mut node).unwrap();
    assert!(matches!(
        client.outcome(after),
        Some(Outcome::Answered(ServerMessage::Transport { transport, .. })) if transport.0 > 1
    ));
    let _: LocalId = client.matcher.last_id();
}
