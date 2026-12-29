// One channel on a simulated voice node: the node's group state, and clients whose members get
// its events and whose requests go through the session's checks to it, on a simulated clock.
// Delivery is in order per client, as the voice socket's seq'd stream is. A paused session's
// events wait for its resume, as the node's replay holds them; its requests wait too, as the
// matcher parks them and sends them again after the resume.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use pylon_e2ee::{Codec, Decryptor, Encryptor, Format, FrameError, Source};
use pylon_voice_e2ee::{
    E2eeMember, EngineId, EngineKey, EngineKeyError, Fatal, FatalReason, Now, Output, ReceiveKey,
    SendingKey, Status, StatusKind,
};
use pylon_voice_signal::{ErrorCode, GroupEvent, GroupParams, GroupRequest};

use super::node::{
    E2eeConfig, GroupInput, GroupState, KeyPackageBudget, MemberRef, session_request,
};

/// A unix time in 2026, so key package lifetimes are realistic.
const UNIX_START: u64 = 1_797_000_000;

/// What a group member is to the harness: the Rust member, or one run elsewhere (the Electron
/// worker in Node).
pub trait Peer {
    fn client_id(&self) -> u64;
    fn join(&mut self, params: &GroupParams, moved: bool, now: Now) -> Vec<Output>;
    fn leave(&mut self) -> Vec<Output>;
    /// The session ended; a new one will join.
    fn session_ended(&mut self) -> Vec<Output>;
    /// The socket is down; the session waits to be resumed.
    fn detach(&mut self) -> Vec<Output>;
    fn resume(&mut self, now: Now) -> Vec<Output>;
    fn event(&mut self, event: &GroupEvent, now: Now) -> Vec<Output>;
    fn request_failed(
        &mut self,
        request: &GroupRequest,
        code: ErrorCode,
        message: &str,
        now: Now,
    ) -> Vec<Output>;
    fn poll(&mut self, now: Now) -> Vec<Output>;
    fn deadline(&self) -> Option<Instant>;
    fn status(&mut self) -> Status;
    /// The sending key and the kid an engine of this client seals with.
    fn engine_key(&mut self) -> Option<(SendingKey, u8)>;
    /// Whether outputs report receive keys, so frames to it can be checked here.
    fn reports_receive_keys(&self) -> bool {
        true
    }
    /// The Rust member, when it is one.
    fn as_member(&mut self) -> Option<&mut E2eeMember> {
        None
    }
}

impl Peer for E2eeMember {
    fn client_id(&self) -> u64 {
        E2eeMember::client_id(self)
    }
    fn join(&mut self, params: &GroupParams, moved: bool, now: Now) -> Vec<Output> {
        E2eeMember::join(self, Some(params), moved, now)
    }
    fn leave(&mut self) -> Vec<Output> {
        E2eeMember::leave(self)
    }
    fn session_ended(&mut self) -> Vec<Output> {
        E2eeMember::session_ended(self)
    }
    fn detach(&mut self) -> Vec<Output> {
        E2eeMember::detach(self)
    }
    fn resume(&mut self, now: Now) -> Vec<Output> {
        E2eeMember::resume(self, now)
    }
    fn event(&mut self, event: &GroupEvent, now: Now) -> Vec<Output> {
        self.handle_event(event, now)
    }
    fn request_failed(
        &mut self,
        request: &GroupRequest,
        code: ErrorCode,
        message: &str,
        now: Now,
    ) -> Vec<Output> {
        E2eeMember::request_failed(self, request, code, message, now)
    }
    fn poll(&mut self, now: Now) -> Vec<Output> {
        E2eeMember::poll(self, now)
    }
    fn deadline(&self) -> Option<Instant> {
        E2eeMember::deadline(self)
    }
    fn status(&mut self) -> Status {
        E2eeMember::status(self)
    }
    fn engine_key(&mut self) -> Option<(SendingKey, u8)> {
        let engine = self.register_engine().ok()?;
        self.release_engine(engine.engine);
        Some((engine.key, engine.kid))
    }
    fn as_member(&mut self) -> Option<&mut E2eeMember> {
        Some(self)
    }
}

pub struct Client {
    pub peer: Box<dyn Peer>,
    /// The membership of the current session, while in the channel.
    pub member_ref: Option<MemberRef>,
    budget: KeyPackageBudget,
    /// The socket is down and the session waits to be resumed.
    pub paused: bool,
    held_events: Vec<GroupEvent>,
    held_requests: Vec<GroupRequest>,
    /// Key packages to drop on the way to the node, as if lost with the socket.
    pub lose_key_packages: usize,
    /// Commits to drop on the way to the node, as if this client were too slow.
    pub lose_commits: usize,
    /// Readies to drop on the way to the node, which then waits out its ready deadline.
    pub lose_readies: usize,
    /// Installed receive keys, as `RecvSession` would hold them.
    pub keys: HashMap<(u64, u8), ReceiveKey>,
    pub sending: Option<SendingKey>,
    pub fatal: Option<Fatal>,
    pub media_ready: bool,
    pub key_frame_requests: usize,
    /// The codes of the requests the session refused, in order.
    pub refused: Vec<ErrorCode>,
    /// Every request the member asked to send, in order.
    pub sent: Vec<GroupRequest>,
    /// Every event delivered to it, in order.
    pub seen: Vec<GroupEvent>,
    /// Every output, in order.
    pub outputs: Vec<Output>,
}

impl Client {
    pub fn id(&self) -> u64 {
        self.peer.client_id()
    }

    pub fn key_packages_sent(&self) -> usize {
        self.sent
            .iter()
            .filter(|r| matches!(r, GroupRequest::KeyPackage { .. }))
            .count()
    }

    /// The epochs this client holds a key of `sender` for.
    pub fn epochs_of(&self, sender: u64) -> Vec<u8> {
        let mut epochs: Vec<u8> = self
            .keys
            .keys()
            .filter(|(s, _)| *s == sender)
            .map(|(_, e)| *e)
            .collect();
        epochs.sort_unstable();
        epochs
    }

    fn apply(&mut self, outputs: &[Output]) {
        for output in outputs {
            match output {
                Output::SetKey(key) => {
                    self.keys.insert((key.sender, key.epoch), key.clone());
                }
                Output::RemoveKey { sender, epoch } => {
                    self.keys.remove(&(*sender, *epoch));
                }
                Output::SendingKey(key) => self.sending = key.clone(),
                Output::Fatal(fatal) => self.fatal = Some(fatal.clone()),
                Output::MediaReady(ready) => self.media_ready = *ready,
                Output::SendKeyFrames => self.key_frame_requests += 1,
                Output::Request(request) => self.sent.push(request.clone()),
            }
        }
        self.outputs.extend(outputs.iter().cloned());
    }
}

pub struct Call {
    pub node: GroupState,
    start: Instant,
    pub now: Instant,
    pub clients: Vec<Client>,
    next_generation: u64,
    events: VecDeque<(usize, GroupEvent)>,
    requests: VecDeque<(usize, GroupRequest)>,
}

impl Call {
    pub fn new() -> Self {
        Self::with_channel(1)
    }

    pub fn with_channel(channel: u64) -> Self {
        Self::with_config(channel, E2eeConfig::default())
    }

    pub fn with_config(channel: u64, config: E2eeConfig) -> Self {
        let now = Instant::now();
        Self {
            node: GroupState::new(channel, 7, config),
            start: now,
            now,
            clients: Vec::new(),
            next_generation: 0,
            events: VecDeque::new(),
            requests: VecDeque::new(),
        }
    }

    pub fn params(&self) -> GroupParams {
        self.node.params()
    }

    pub fn clock(&self) -> Now {
        Now::new(
            self.now,
            UNIX_START + self.now.duration_since(self.start).as_secs(),
        )
    }

    fn new_member_ref(&mut self, client_id: u64) -> MemberRef {
        self.next_generation += 1;
        MemberRef {
            client_id,
            generation: self.next_generation,
        }
    }

    /// A Rust member joins voice in this channel with a new session.
    pub fn add(&mut self, client_id: u64) -> usize {
        self.add_peer(Box::new(E2eeMember::new(client_id)))
    }

    /// A Rust member joins voice in this channel with a new session, and its first `lost` key
    /// packages never reach the node.
    pub fn add_losing_key_packages(&mut self, client_id: u64, lost: usize) -> usize {
        self.add_peer_with(Box::new(E2eeMember::new(client_id)), lost)
    }

    /// `peer` joins voice in this channel with a new session.
    pub fn add_peer(&mut self, peer: Box<dyn Peer>) -> usize {
        self.add_peer_with(peer, 0)
    }

    fn add_peer_with(&mut self, peer: Box<dyn Peer>, lose_key_packages: usize) -> usize {
        let client = Client {
            member_ref: None,
            budget: KeyPackageBudget::new(self.node.config(), self.now),
            paused: false,
            held_events: Vec::new(),
            held_requests: Vec::new(),
            lose_key_packages,
            lose_commits: 0,
            lose_readies: 0,
            keys: HashMap::new(),
            sending: None,
            fatal: None,
            media_ready: false,
            key_frame_requests: 0,
            refused: Vec::new(),
            sent: Vec::new(),
            seen: Vec::new(),
            outputs: Vec::new(),
            peer,
        };
        self.clients.push(client);
        let at = self.clients.len() - 1;
        self.enter(at, false);
        at
    }

    /// Takes a client out of this channel, for `move_in` on another.
    pub fn move_out(&mut self, at: usize) -> Client {
        let mut client = self.clients.remove(at);
        if let Some(member) = client.member_ref.take() {
            let effects = self.node.handle(GroupInput::Left(member), self.now);
            self.route(effects);
        }
        self.pump();
        client
    }

    /// A client moved here from another channel: a new membership, and a join with `moved`.
    pub fn move_in(&mut self, client: Client) -> usize {
        self.clients.push(client);
        let at = self.clients.len() - 1;
        self.enter(at, true);
        at
    }

    fn enter(&mut self, at: usize, moved: bool) {
        let member = self.new_member_ref(self.clients[at].id());
        self.clients[at].member_ref = Some(member);
        let params = self.params();
        let now = self.clock();
        let outputs = self.clients[at].peer.join(&params, moved, now);
        self.take_outputs(at, outputs);
        self.pump();
    }

    /// The client leaves voice.
    pub fn leave(&mut self, at: usize) {
        let outputs = self.clients[at].peer.leave();
        self.take_outputs(at, outputs);
        if let Some(member) = self.clients[at].member_ref.take() {
            let effects = self.node.handle(GroupInput::Left(member), self.now);
            self.route(effects);
        }
        self.pump();
    }

    /// The node drops the client's membership and the member never hears of it: it keeps its
    /// group and gets no more events.
    pub fn forget_session(&mut self, at: usize) {
        if let Some(member) = self.clients[at].member_ref.take() {
            let effects = self.node.handle(GroupInput::Left(member), self.now);
            self.route(effects);
        }
        self.pump();
    }

    /// The client's voice session ends and a new one joins the same channel.
    pub fn new_session(&mut self, at: usize) {
        let outputs = self.clients[at].peer.session_ended();
        self.take_outputs(at, outputs);
        if let Some(member) = self.clients[at].member_ref.take() {
            let effects = self.node.handle(GroupInput::Left(member), self.now);
            self.route(effects);
        }
        let client = &mut self.clients[at];
        client.paused = false;
        client.held_events.clear();
        client.held_requests.clear();
        client.budget = KeyPackageBudget::new(self.node.config(), self.now);
        self.enter(at, false);
    }

    /// The client's socket closes; the session waits to be resumed, and the member hears of it.
    pub fn pause(&mut self, at: usize) {
        self.clients[at].paused = true;
        let outputs = self.clients[at].peer.detach();
        self.take_outputs(at, outputs);
        if let Some(member) = self.clients[at].member_ref {
            let effects = self.node.handle(GroupInput::Paused(member), self.now);
            self.route(effects);
        }
        self.pump();
    }

    /// The paused session is resumed: the node replays what it held, the parked requests go
    /// out, and the member hears of the resume.
    pub fn resume(&mut self, at: usize) {
        self.clients[at].paused = false;
        if let Some(member) = self.clients[at].member_ref {
            let effects = self.node.handle(GroupInput::Resumed(member), self.now);
            self.route(effects);
        }
        let held: Vec<GroupEvent> = std::mem::take(&mut self.clients[at].held_events);
        for event in held {
            self.events.push_back((at, event));
        }
        let parked: Vec<GroupRequest> = std::mem::take(&mut self.clients[at].held_requests);
        for request in parked {
            self.requests.push_back((at, request));
        }
        self.pump();
        let now = self.clock();
        let outputs = self.clients[at].peer.resume(now);
        self.take_outputs(at, outputs);
        self.pump();
    }

    /// Delivers `event` to the client as if the node sent it, outside the node's own flow.
    pub fn inject(&mut self, at: usize, event: GroupEvent) {
        self.events.push_back((at, event));
        self.pump();
    }

    fn take_outputs(&mut self, at: usize, outputs: Vec<Output>) {
        self.clients[at].apply(&outputs);
        for output in outputs {
            if let Output::Request(request) = output {
                self.requests.push_back((at, request));
            }
        }
    }

    fn route(&mut self, effects: Vec<super::node::Effect>) {
        for effect in effects {
            for (at, client) in self.clients.iter_mut().enumerate() {
                let Some(member) = client.member_ref else {
                    continue;
                };
                if !effect.to.contains(&member) {
                    continue;
                }
                if client.paused {
                    client.held_events.push(effect.event.clone());
                } else {
                    self.events.push_back((at, effect.event.clone()));
                }
            }
        }
    }

    /// Delivers everything in flight, both ways, until nothing is.
    pub fn pump(&mut self) {
        loop {
            if let Some((at, request)) = self.requests.pop_front() {
                self.send_request(at, request);
                continue;
            }
            if let Some((at, event)) = self.events.pop_front() {
                let now = self.clock();
                self.clients[at].seen.push(event.clone());
                let outputs = self.clients[at].peer.event(&event, now);
                self.take_outputs(at, outputs);
                continue;
            }
            break;
        }
    }

    fn send_request(&mut self, at: usize, request: GroupRequest) {
        let now = self.clock();
        let client = &mut self.clients[at];
        let Some(member) = client.member_ref else {
            return;
        };
        if client.paused {
            client.held_requests.push(request);
            return;
        }
        if matches!(request, GroupRequest::KeyPackage { .. }) && client.lose_key_packages > 0 {
            client.lose_key_packages -= 1;
            return;
        }
        if matches!(request, GroupRequest::Commit { .. }) && client.lose_commits > 0 {
            client.lose_commits -= 1;
            return;
        }
        if matches!(request, GroupRequest::Ready { .. }) && client.lose_readies > 0 {
            client.lose_readies -= 1;
            return;
        }
        match session_request(member, &mut client.budget, &request, now.at) {
            Ok(input) => {
                let effects = self.node.handle(input, now.at);
                self.route(effects);
            }
            Err((code, message)) => {
                self.clients[at].refused.push(code);
                let outputs = self.clients[at]
                    .peer
                    .request_failed(&request, code, &message, now);
                self.take_outputs(at, outputs);
            }
        }
    }

    /// Runs the clock forward by `span`, firing the node's and the members' timers as they come
    /// due.
    pub fn run_for(&mut self, span: Duration) {
        let until = self.now + span;
        loop {
            self.pump();
            let next = self
                .clients
                .iter()
                .filter_map(|client| client.peer.deadline())
                .chain(self.node.deadline())
                .min();
            match next {
                Some(next) if next <= until => {
                    self.now = self.now.max(next);
                    let effects = self.node.tick(self.now);
                    self.route(effects);
                    let now = self.clock();
                    for at in 0..self.clients.len() {
                        if self.clients[at]
                            .peer
                            .deadline()
                            .is_some_and(|d| d <= self.now)
                        {
                            let outputs = self.clients[at].peer.poll(now);
                            self.take_outputs(at, outputs);
                        }
                    }
                }
                _ => break,
            }
        }
        self.now = until;
        self.pump();
    }

    /// Runs until the node has nothing in progress, within ten seconds of simulated time.
    pub fn settle(&mut self) {
        for _ in 0..200 {
            self.run_for(Duration::from_millis(50));
            if self.node.is_idle() && self.events.is_empty() && self.requests.is_empty() {
                return;
            }
        }
        panic!("the node never settled");
    }

    pub fn status(&mut self, at: usize) -> Status {
        self.clients[at].peer.status()
    }

    /// Every client in `members` is ready in the node's current epoch with the same call code and
    /// a roster of exactly them.
    pub fn assert_agree(&mut self, members: &[usize]) {
        let epoch = self.node.epoch().expect("no group");
        let mut ids: Vec<u64> = members.iter().map(|at| self.clients[*at].id()).collect();
        ids.sort_unstable();
        let mut leaves = self.node.leaves();
        leaves.sort_unstable();
        assert_eq!(leaves, ids, "the node's leaves");
        let mut code = None;
        for &at in members {
            let status = self.status(at);
            assert_eq!(status.kind, StatusKind::Ready, "client {at}: {status:?}");
            assert_eq!(status.epoch, Some(epoch), "client {at}'s epoch");
            assert!(status.media_ready);
            let mut roster = status.roster.clone();
            roster.sort_unstable();
            assert_eq!(roster, ids, "client {at}'s roster");
            let call_code = status.call_code.expect("a call code");
            match &code {
                None => code = Some(call_code),
                Some(code) => assert_eq!(&call_code, code, "client {at}'s call code"),
            }
        }
    }

    /// Every client in `members` hears every other: a frame sealed with the sender's engine key
    /// opens with the keys the receiver was handed for that sender.
    pub fn assert_everyone_hears_everyone(&mut self, members: &[usize]) {
        for &from in members {
            for &to in members {
                if from != to && self.clients[to].peer.reports_receive_keys() {
                    let frame = [from as u8, to as u8, 0xAA, 0x55, 7, 7, 7];
                    let sealed = self.seal(from, &frame);
                    assert_eq!(
                        self.open(to, self.clients[from].id(), &sealed),
                        Ok(frame.to_vec()),
                        "{to} can't hear {from}"
                    );
                }
            }
        }
    }

    /// A frame sealed as a native engine of client `from` seals it.
    pub fn seal(&mut self, from: usize, frame: &[u8]) -> Vec<u8> {
        let (key, kid) = self.clients[from]
            .peer
            .engine_key()
            .expect("the sender has a sending key");
        seal_with(&key, kid, frame)
    }

    /// Opens a frame from `sender` with the receive keys client `to` holds for it.
    pub fn open(&self, to: usize, sender: u64, sealed: &[u8]) -> Result<Vec<u8>, FrameError> {
        open_with(self.clients[to].keys.values(), sender, sealed)
    }

    fn member(&mut self, at: usize) -> &mut E2eeMember {
        self.clients[at].peer.as_member().expect("a Rust member")
    }

    pub fn register_engine(&mut self, at: usize) -> Result<EngineKey, EngineKeyError> {
        self.member(at).register_engine()
    }

    pub fn release_engine(&mut self, at: usize, engine: EngineId) {
        self.member(at).release_engine(engine);
    }

    pub fn engine_kid(&mut self, at: usize, engine: EngineId) -> Option<u8> {
        self.member(at).engine_kid(engine)
    }

    pub fn fatal_reason(&self, at: usize) -> Option<FatalReason> {
        self.clients[at].fatal.as_ref().map(|fatal| fatal.reason)
    }
}

pub fn seal_with(key: &SendingKey, kid: u8, frame: &[u8]) -> Vec<u8> {
    let mut encryptor = Encryptor::new(kid, 1000);
    encryptor.set_key(Format::from_id(key.format).unwrap(), key.epoch, &key.key);
    encryptor
        .encrypt(Codec::Opus, &Source::mic(), frame)
        .unwrap()
}

pub fn open_with<'a>(
    keys: impl Iterator<Item = &'a ReceiveKey>,
    sender: u64,
    sealed: &[u8],
) -> Result<Vec<u8>, FrameError> {
    let mut decryptor = Decryptor::new(1024);
    for key in keys.filter(|key| key.sender == sender) {
        decryptor.set_key(Format::from_id(key.format).unwrap(), key.epoch, &key.key);
    }
    decryptor.decrypt(Codec::Opus, &Source::mic(), sealed)
}
