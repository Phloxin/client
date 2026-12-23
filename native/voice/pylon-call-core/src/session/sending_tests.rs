// A share and a camera sent from inside a call, against an event server and a voice node of the
// tests' own on this machine. Both keep what they are asked for as the real ones do: leases, moves,
// transports and their number, sources, and a session that can be resumed. Every transport the node
// makes leads to a stand-in that connects, so what is sent arrives and can be counted.
//
// The share is a test pattern and the camera the drawn one, both encoded on the CPU: nothing of the
// desktop is captured, no camera is opened and no GPU is asked. Our side says what it did through
// the host's events; the servers' log has what they were asked, in the order it came to both.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use futures_util::{SinkExt, StreamExt};
use pylon_call_api::{
    Notice, Optimize, PreferredCodec, ShareOptions, ShareRequest, ShareSound, ShareState,
    ShareTarget, VideoSettings, VideoSource,
};
use pylon_media::{Event, IceState, Stats, stand_in::StandInNode, video::decode::probe_software};
use pylon_voice_e2ee::{KEY_LEN, SendingKey};
use tokio::{
    net::TcpListener,
    sync::mpsc::{UnboundedSender, unbounded_channel},
    task::AbortHandle,
    time::{sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, accept_async, tungstenite::Message};

use super::{sending::Sides, *};
use crate::{
    SendingStats,
    auth::AuthTiming,
    media::tests as media_tests,
    share::{self, source::ShareInput},
    transports,
};

const ME: &str = "100";
const LOBBY: &str = "383686472366030848";
const ATTIC: &str = "383686472366030849";

/// How long a test waits for what must come.
const WAIT: Duration = Duration::from_secs(15);

fn router() -> Value {
    let router = include_str!("../../testdata/router-rtp-capabilities-dev-node.json");
    serde_json::from_str(router).unwrap()
}

// ─── The servers ─────────────────────────────────────────────────

/// A transport on the node.
struct Transport {
    sends: bool,
    node: StandInNode,
}

/// A source on the node.
struct Source {
    kind: String,
    stream_key: Option<String>,
    transport: u64,
    paused: bool,
}

#[derive(Default)]
struct State {
    log: Vec<String>,
    /// The leases, and whether a source of each has been on the node.
    streams: BTreeMap<String, bool>,
    granted: u32,
    transports: BTreeMap<u64, Transport>,
    /// The most transports there were at once.
    most: usize,
    sources: BTreeMap<u64, Source>,
    channel: String,
    /// What the session was told, by its number in the session's stream, to replay in a resume.
    said: Vec<Value>,
    voice: Option<UnboundedSender<Message>>,
    voice_tasks: Vec<AbortHandle>,
    events: Option<UnboundedSender<Value>>,
    events_tasks: Vec<AbortHandle>,
    event_sessions: u32,
    /// The requests that are not answered.
    ignores: Vec<&'static str>,
    /// The backend refuses to move us.
    refuses_moves: bool,
    /// A move is told by the node before the backend tells of it.
    node_moves_first: bool,
    /// The node takes no connection.
    refuses_voice: bool,
    groups: u32,
}

impl State {
    /// Sends `ev` in the session's stream.
    fn say(&mut self, ev: Value) {
        let frame = json!({ "seq": self.said.len() + 1, "ev": ev });
        self.said.push(frame.clone());
        self.send(&frame);
    }

    fn send(&self, frame: &Value) {
        if let Some(voice) = &self.voice {
            let _ = voice.send(Message::text(frame.to_string()));
        }
    }

    fn event(&self, frame: Value) {
        if let Some(events) = &self.events {
            let _ = events.send(frame);
        }
    }

    fn drop_source(&mut self, node: u64) {
        let Some(key) = self.sources.remove(&node).and_then(|gone| gone.stream_key) else {
            return;
        };
        let left = self.sources.values();
        if !left
            .into_iter()
            .any(|source| source.stream_key.as_ref() == Some(&key))
        {
            self.streams.remove(&key);
        }
    }

    /// The channel as it is told to a client that comes into it.
    fn snapshot(&self) -> Value {
        json!({ "Channel": {
            "channel_id": self.channel, "clients": ["200"], "sources": [], "speakers": [],
            "group": { "ciphersuite": 1, "external_sender": external_sender(), "format": 1 },
        }})
    }

    fn voice_state(&self, channel: Option<&str>) {
        self.event(
            json!({ "op": op::DISPATCH, "seq": 2, "event": "VoiceStateUpdate", "data": {
                "client_id": ME, "channel_id": channel, "self_mute": false, "self_deaf": false,
                "server_mute": false, "server_deaf": false, "connected": channel.is_some(),
            }}),
        );
    }

    /// The node closes what we send in the channel we leave, not its transports, and tells us of the
    /// channel we are in now. The backend takes our stream away and tells where we are.
    fn move_us(&mut self, channel: &str) {
        self.channel = channel.into();
        self.streams.clear();
        if !self.node_moves_first {
            self.voice_state(Some(channel));
        }
        let ours: Vec<u64> = self.of_video().map(|(node, _)| node).collect();
        for node in &ours {
            self.sources.remove(node);
        }
        if !ours.is_empty() {
            self.say(json!({ "Closed": { "nodes": ours } }));
        }
        self.say(self.snapshot());
        if self.node_moves_first {
            self.voice_state(Some(channel));
        }
    }

    fn of_video(&self) -> impl Iterator<Item = (u64, &Source)> {
        let video = |source: &Source| source.kind != "Microphone";
        let sources = self.sources.iter().map(|(node, source)| (*node, source));
        sources.filter(move |(_, source)| video(source))
    }

    /// Answers a frame of the event socket.
    fn on_event(&mut self, frame: &Value, endpoint: &str) {
        let what = frame["op"].as_u64().unwrap() as u32;
        let (data, nonce) = (&frame["data"], &frame["nonce"]);
        let refuse = |code: &str| {
            json!({ "op": op::ERROR, "nonce": nonce, "data": {
                "op": what, "code": code, "message": "refused",
            }})
        };
        match what {
            op::VOICE_STATE_UPDATE => match data["channel_id"].as_str() {
                None => {
                    self.log.push("op 5 out".into());
                    self.streams.clear();
                    self.voice_state(None);
                }
                Some(wanted) if self.channel.is_empty() => {
                    self.channel = wanted.into();
                    self.event(ticket(nonce, endpoint));
                }
                Some(wanted) if wanted != self.channel => {
                    self.log.push("op 5".into());
                    if self.refuses_moves {
                        self.event(refuse("missing_permissions"));
                    } else {
                        self.move_us(wanted);
                    }
                }
                Some(_) => {}
            },
            op::REQUEST_VOICE_TICKET => self.event(ticket(nonce, endpoint)),
            op::CREATE_STREAM => {
                self.log.push("op 8".into());
                if self.ignores.contains(&"op 8") {
                    return;
                }
                if self.streams.values().any(|published| *published) {
                    self.event(refuse("already_streaming"));
                    return;
                }
                self.streams.clear();
                self.granted += 1;
                let key = format!("k{}", self.granted);
                self.streams.insert(key.clone(), false);
                let granted = json!({ "stream_key": key });
                self.event(json!({ "op": op::STREAM_CREATED, "nonce": nonce, "data": granted }));
            }
            op::END_STREAM => {
                let key = data["stream_key"].as_str().unwrap();
                self.log.push(format!("op 11 {key}"));
                if self.streams.remove(key).is_none() {
                    self.event(refuse("stream_not_found"));
                }
            }
            _ => {}
        }
    }

    /// Answers a request of the voice socket.
    fn on_voice(&mut self, request: &Value) {
        let Some((name, body)) = request.as_object().and_then(|named| named.iter().next()) else {
            return;
        };
        let line = match name.as_str() {
            "CreateSource" => format!("CreateSource {}", body["kind"].as_str().unwrap()),
            "CreateTransport" => format!("CreateTransport {}", body["direction"].as_str().unwrap()),
            "SetSourcePaused" => format!("SetSourcePaused {}", body["paused"]),
            "Close" => {
                let source = body["node"]
                    .as_u64()
                    .and_then(|node| self.sources.get(&node));
                format!("Close {}", source.map_or("nothing", |source| &source.kind))
            }
            name => name.into(),
        };
        self.log.push(line.clone());
        if self.ignores.contains(&&*line) {
            return;
        }
        match name.as_str() {
            "Identify" => {
                self.said.clear();
                self.sources.clear();
                self.transports.clear();
                self.streams.retain(|_, published| !*published);
                self.send(&json!({ "ev": { "Session": { "id": "9", "resume_token": "x" } } }));
                self.say(json!({ "RoutingParams": { "router_capabilities": router() } }));
            }
            "Resume" => {
                self.send(&json!({ "ev": { "Resumed": { "resume_token": "y" } } }));
                let seen = body["last_seq"].as_u64().unwrap_or(0) as usize;
                for missed in &self.said[seen..] {
                    self.send(missed);
                }
            }
            "SetCapabilities" => self.say(self.snapshot()),
            "Sync" => self.say(json!({ "Done": { "callback": body["callback"] } })),
            "CreateTransport" => {
                let id = body["new_transport"].as_u64().unwrap();
                let node = StandInNode::new(&router());
                let parameters = node.transport().clone();
                let sends = body["direction"] == "Send";
                self.transports.insert(id, Transport { sends, node });
                self.most = self.most.max(self.transports.len());
                self.say(json!({ "Transport": { "transport": id, "parameters": parameters } }));
            }
            "ConnectTransport" => {
                let id = body["transport"].as_u64().unwrap();
                let dtls = &body["transport_parameters"]["dtlsParameters"];
                self.transports.get_mut(&id).unwrap().node.connect(dtls);
                self.say(json!({ "TransportConnected": { "transport": id } }));
            }
            "CloseTransport" => {
                let id = body["transport"].as_u64().unwrap();
                assert!(self.transports.remove(&id).is_some(), "no such transport");
                let on_it = |source: &Source| source.transport == id;
                let gone: Vec<u64> = self
                    .sources
                    .iter()
                    .filter(|(_, s)| on_it(s))
                    .map(|(n, _)| *n)
                    .collect();
                for node in &gone {
                    self.drop_source(*node);
                }
                if !gone.is_empty() {
                    self.say(json!({ "Closed": { "nodes": gone } }));
                }
                self.say(json!({ "TransportClosed": { "transport": id } }));
            }
            "CreateSource" => {
                let kind = body["kind"].as_str().unwrap();
                let key = body["stream_key"].as_str();
                if let Some(key) = key {
                    let leased = self.streams.get_mut(key).expect("no such lease");
                    *leased = true;
                }
                let source = Source {
                    kind: kind.into(),
                    stream_key: key.map(str::to_owned),
                    transport: body["transport"].as_u64().unwrap(),
                    paused: false,
                };
                let attr = match kind {
                    "Stream" => json!({ "codec": "H264High", "stream_key": key }),
                    "Webcam" => json!({ "codec": "H264" }),
                    _ => Value::Null,
                };
                self.sources
                    .insert(body["new_node"].as_u64().unwrap(), source);
                self.say(json!({ "Source": {
                    "node": body["new_node"], "kind": { "type": kind, "attr": attr },
                }}));
            }
            "SetSourcePaused" => {
                let source = self
                    .sources
                    .get_mut(&body["node"].as_u64().unwrap())
                    .unwrap();
                source.paused = body["paused"] == true;
            }
            "Close" => {
                let node = body["node"].as_u64().unwrap();
                if self.sources.contains_key(&node) {
                    self.drop_source(node);
                    self.say(json!({ "Closed": { "nodes": [node] } }));
                }
            }
            "Group" if body.get("KeyPackage").is_some() => {
                self.groups += 1;
                let id = base64(&u64::from(self.groups).to_be_bytes());
                self.say(json!({ "Group": { "CreateGroup": { "group_id": id } } }));
            }
            _ => {}
        }
    }

    /// The transport the source of `kind` is on.
    fn node_of(&self, kind: &str) -> Option<&StandInNode> {
        let source = self.sources.values().find(|source| source.kind == kind)?;
        self.transports.get(&source.transport).map(|on| &on.node)
    }

    /// How many pictures of the source of `kind` came over the transport it is on now.
    fn pictures(&self, kind: &str) -> usize {
        let Some(node) = self.node_of(kind) else {
            return 0;
        };
        let seen = node.seen();
        seen.ssrcs().into_iter().map(|ssrc| seen.ends(ssrc)).sum()
    }

    /// The epochs the pictures of `kind` were sealed under, in the order they came on each stream.
    fn epochs(&self, kind: &str) -> Vec<Vec<u8>> {
        let seen = self.node_of(kind).expect("it is not sent").seen();
        let sealed = |ssrc| {
            let frames = seen.frames(ssrc).into_iter();
            // A sealed frame ends in its kid, its epoch, the size of all that and a mark.
            let epoch = |data: Vec<u8>| match data[..] {
                [.., epoch, _, 0xfa, 0xfa] => epoch,
                _ => panic!("a picture that is not sealed"),
            };
            frames.map(|frame| epoch(frame.data)).collect()
        };
        seen.ssrcs().into_iter().map(sealed).collect()
    }

    fn sending_transports(&self) -> usize {
        self.transports.values().filter(|on| on.sends).count()
    }
}

fn ticket(nonce: &Value, endpoint: &str) -> Value {
    let data = json!({ "ticket": "t", "voice_endpoint": endpoint });
    json!({ "op": op::VOICE_TICKET, "nonce": nonce, "data": data })
}

/// The sender the node's proposals come from: an MLS `ExternalSender` with a key nobody signs with
/// here and a basic credential.
fn external_sender() -> String {
    let mut bytes = vec![32];
    bytes.extend([7; 32]);
    bytes.extend([0, 1, 4]);
    bytes.extend(b"node");
    base64(&bytes)
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let byte = |n: usize| u32::from(*chunk.get(n).unwrap_or(&0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for n in 0..4 {
            text.push(match n <= chunk.len() {
                true => DIGITS[(bits >> (18 - 6 * n)) as usize & 63] as char,
                false => '=',
            });
        }
    }
    text
}

#[derive(Clone)]
struct Servers {
    ws_url: String,
    state: Arc<Mutex<State>>,
}

impl Servers {
    async fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let voice = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", voice.local_addr().unwrap());
        let events = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_url = format!("ws://{}/ws?v=1", events.local_addr().unwrap());
        let of_voice = state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = voice.accept().await {
                if of_voice.lock().unwrap().refuses_voice {
                    continue;
                }
                let ws = accept_async(MaybeTlsStream::Plain(stream)).await.unwrap();
                let (mut out, mut into) = ws.split();
                let (tx, mut rx) = unbounded_channel::<Message>();
                let writing = tokio::spawn(async move {
                    while let Some(message) = rx.recv().await {
                        let last = matches!(message, Message::Close(_));
                        if out.send(message).await.is_err() || last {
                            return;
                        }
                    }
                });
                let state = of_voice.clone();
                of_voice.lock().unwrap().voice = Some(tx);
                let writer = writing.abort_handle();
                let reading = tokio::spawn(async move {
                    while let Some(Ok(Message::Text(text))) = into.next().await {
                        let request = serde_json::from_str(&text).unwrap();
                        state.lock().unwrap().on_voice(&request);
                    }
                    // The client closed it: the socket goes with both of its halves.
                    writing.abort();
                });
                of_voice.lock().unwrap().voice_tasks = vec![writer, reading.abort_handle()];
            }
        });
        let of_events = state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = events.accept().await {
                let ws = accept_async(MaybeTlsStream::Plain(stream)).await.unwrap();
                let tasks = event_session(ws, of_events.clone(), endpoint.clone());
                of_events.lock().unwrap().events_tasks = tasks;
            }
        });
        Self { ws_url, state }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.state().log)
    }

    /// Both ends of the voice socket are gone, without a close.
    fn cut_voice(&self) {
        let mut state = self.state();
        state.voice = None;
        for task in state.voice_tasks.drain(..) {
            task.abort();
        }
    }

    /// The node ends the session, and everything of it goes.
    fn end_session(&self) {
        use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
        let state = self.state();
        let close = CloseFrame {
            code: CloseCode::from(4008),
            reason: "".into(),
        };
        let _ = state
            .voice
            .as_ref()
            .unwrap()
            .send(Message::Close(Some(close)));
    }

    fn cut_events(&self) {
        let mut state = self.state();
        state.events = None;
        for task in state.events_tasks.drain(..) {
            task.abort();
        }
    }
}

fn event_session(ws: Ws, state: Arc<Mutex<State>>, endpoint: String) -> Vec<AbortHandle> {
    let (mut out, mut into) = ws.split();
    let (tx, mut rx) = unbounded_channel::<Value>();
    let writing = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if out.send(Message::text(frame.to_string())).await.is_err() {
                return;
            }
        }
    });
    let writer = writing.abort_handle();
    let reading =
        tokio::spawn(async move {
            while let Some(Ok(Message::Text(text))) = into.next().await {
                let frame: Value = serde_json::from_str(&text).unwrap();
                let mut state = state.lock().unwrap();
                if frame["op"] != op::IDENTIFY {
                    state.on_event(&frame, &endpoint);
                    continue;
                }
                state.events = Some(tx.clone());
                let resumed = state.event_sessions > 0;
                state.event_sessions += 1;
                state.event(json!({ "op": op::IDENTIFIED, "data": {
                    "session_id": "3001", "resumed": resumed, "heartbeat_interval_ms": 10_000,
                }}));
                if !resumed {
                    state.event(json!({ "op": op::DISPATCH, "seq": 1, "event": "Ready", "data": {
                    "clients": [{ "id": ME, "name": "alice" }, { "id": "200", "name": "bob" }],
                    "voice_states": [],
                    "channels": [
                        { "id": LOBBY, "name": "Lobby", "type": "voice" },
                        { "id": ATTIC, "name": "Attic", "type": "voice" },
                    ],
                }}));
                }
            }
            writing.abort();
        });
    vec![writer, reading.abort_handle()]
}

// ─── Our side ────────────────────────────────────────────────────

/// A call with a tone for its microphone, and what our side told its host.
struct Call {
    servers: Servers,
    commands: UnboundedSender<CallCommand>,
    told: Arc<Mutex<Vec<CallEvent>>>,
    link: Link,
    voice: VoiceSession,
    ticket: Option<VoiceTicket>,
}

fn args(more: &str) -> Join {
    let words = format!("join --host localhost --user alice --channel Lobby {more}");
    match crate::args::parse(words.split_whitespace().map(String::from)) {
        Ok(crate::args::Command::Join(mut join)) => {
            join.sends.test_sources = true;
            join
        }
        _ => panic!("the join's arguments did not parse: {words}"),
    }
}

impl Call {
    /// Up to the ticket for the voice session.
    async fn new() -> Self {
        Self::with(Sides::on_the_cpu(), "--tone 440", None).await
    }

    async fn with(sides: Sides, more: &str, shown: Option<&media_tests::Host>) -> Self {
        let servers = Servers::start().await;
        let (commands, received) = unbounded_channel();
        let tls = net::tls_config();
        let now = unix_now_ms();
        let account = AccountSession::seeded_for_test(
            &tls,
            "http://127.0.0.1:1".into(),
            "at-0".into(),
            Some(now + 900_000),
            Some("rt-0".into()),
            Some(now),
            AuthTiming::default(),
        );
        let mut config = BusConfig::for_host("localhost");
        config.ws_url = servers.ws_url.clone();
        config.base_delay = Duration::from_millis(200);
        let mut link = Link {
            events: EventBus::start(tls.clone(), account.clone(), config),
            proactive_refresh: None,
            voice: None,
            voice_heard: Heard::now(),
            media: None,
            mic: None,
            device: None,
            speaking: None,
            commands: Commands::new(Some(received)),
            interrupt: watch::channel(false).1,
            stop_at: None,
            nonces: 0,
            declared: false,
        };
        let told = Arc::new(Mutex::new(Vec::new()));
        let tells = told.clone();
        let software = |_: &DecodeAdapter| GpuAnswer {
            probe: Some(probe_software()),
            error: None,
        };
        let host = Host {
            video_output: shown.map(|shown| shown.builder()),
            video_device: shown.map(|_| VideoDevice::SoftwareOnly),
            events: Some(Arc::new(move |event| tells.lock().unwrap().push(event))),
            settings_path: None,
            start_muted: false,
            start_deafened: false,
            machine: Machine {
                audio: AudioBackend::Test,
                ask_gpu: Box::new(software),
                feeds: None,
            },
        };
        let ready = timeout(WAIT, link.ready()).await.unwrap().unwrap().unwrap();
        let args = args(more);
        let channel = find_callable_channel(&ready.channels, &args.channel).unwrap();
        let me = Snowflake::parse(ME).unwrap();
        let entering = enter_with(
            &mut link, &tls, account, &ready, &me, channel, &args, host, sides,
        );
        let entered = timeout(WAIT, entering).await.unwrap().unwrap();
        let (voice, ticket) = entered.expect("the join was stopped");
        Self {
            servers,
            commands,
            told,
            link,
            voice: *voice,
            ticket: Some(ticket),
        }
    }

    fn send(&self, command: CallCommand) {
        self.commands.send(command).unwrap();
    }

    /// Runs the call until `done` of what the servers have and what our side told.
    async fn until(&mut self, what: &str, done: impl Fn(&State, &[CallEvent]) -> bool) {
        if let Some(ticket) = self.ticket.take() {
            self.voice
                .open_session(&mut self.link, ticket)
                .await
                .unwrap();
        }
        let (servers, told) = (self.servers.clone(), self.told.clone());
        let there = async {
            while !done(&servers.state(), &told.lock().unwrap()) {
                sleep(Duration::from_millis(5)).await;
            }
        };
        let reached = tokio::select! {
            ended = self.voice.run(&mut self.link, None) => panic!("the call ended: {ended:?}"),
            reached = timeout(WAIT, there) => reached.is_ok(),
        };
        if !reached {
            let told = self.told.lock().unwrap();
            let told: Vec<_> = told.iter().filter(|event| is_sending(event)).collect();
            panic!(
                "not within {WAIT:?}: {what}\n{:#?}\n{told:#?}",
                self.servers.state().log
            );
        }
    }

    /// Runs the call for `time`.
    async fn go_on(&mut self, time: Duration) {
        let until = StdInstant::now() + time;
        self.until("the time", |_, _| StdInstant::now() >= until)
            .await;
    }

    /// Sends a share and a camera, and runs until both are live and their pictures arrive.
    async fn share_and_camera(&mut self) {
        self.send(camera("synthetic"));
        self.send(CallCommand::StartShare(pattern(30)));
        self.send(CallCommand::StartCamera);
        self.until("both are live", |state, told| {
            both_live(told) && state.pictures("Stream") > 3 && state.pictures("Webcam") > 6
        })
        .await;
    }

    /// Until more pictures of both have come than there are now.
    async fn until_more_pictures(&mut self) {
        let before = {
            let state = self.servers.state();
            (state.pictures("Stream"), state.pictures("Webcam"))
        };
        self.until("more pictures of both", |state, _| {
            state.pictures("Stream") > before.0 + 5 && state.pictures("Webcam") > before.1 + 10
        })
        .await;
    }

    /// How many key frames the share's engine and the camera's made because they were asked to, by
    /// their last reports.
    fn key_frames_asked(&self) -> (u64, u64) {
        let (share, camera) = self.voice.sending.machines();
        let asked = |stats: Option<&Stats>| stats.expect("it reports").key_frames_forced;
        (asked(share.stats()), asked(camera.stats()))
    }

    fn notices(&self) -> Vec<Notice> {
        let told = self.told.lock().unwrap();
        told.iter()
            .filter_map(|event| match event {
                CallEvent::Notice(notice) => Some(notice.clone()),
                _ => None,
            })
            .collect()
    }

    fn forget_told(&self) {
        self.told.lock().unwrap().clear();
    }

    /// Leaves as a stay does: how long that took until the event socket is closed.
    async fn leave(&mut self) -> Duration {
        let began = StdInstant::now();
        self.voice.shutdown(&mut self.link).await;
        self.link.leave(&Snowflake::parse(ME).unwrap()).await;
        self.link.events.close(CLOSE_WAIT).await;
        began.elapsed()
    }
}

fn is_sending(event: &CallEvent) -> bool {
    matches!(
        event,
        CallEvent::Share(_) | CallEvent::Camera(_) | CallEvent::Notice(_) | CallEvent::Sending(_)
    )
}

/// The share's state and the camera's as last told.
fn states(told: &[CallEvent]) -> (Option<&ShareState>, Option<&ShareState>) {
    let share = told.iter().rev().find_map(|event| match event {
        CallEvent::Share(state) => Some(state),
        _ => None,
    });
    let camera = told.iter().rev().find_map(|event| match event {
        CallEvent::Camera(state) => Some(state),
        _ => None,
    });
    (share, camera)
}

fn both_live(told: &[CallEvent]) -> bool {
    let live = |state: Option<&ShareState>| matches!(state, Some(ShareState::Live { .. }));
    let (share, camera) = states(told);
    live(share) && live(camera)
}

fn both_off(told: &[CallEvent]) -> bool {
    states(told) == (Some(&ShareState::Off), Some(&ShareState::Off))
}

/// What was last told of the uplink.
fn sending(told: &[CallEvent]) -> Option<&SendingStats> {
    told.iter().rev().find_map(|event| match event {
        CallEvent::Sending(stats) => Some(stats),
        _ => None,
    })
}

fn pattern(fps: u32) -> ShareRequest {
    ShareRequest {
        target: ShareTarget::Source("test:pattern:320x180@30".into()),
        options: ShareOptions {
            fps,
            height: 1080,
            optimize: Optimize::Motion,
            codec: PreferredCodec::H264,
            sound: ShareSound::Off,
        },
    }
}

fn camera(device: &str) -> CallCommand {
    CallCommand::SetVideo(VideoSettings {
        camera_device: Some(device.into()),
        ..VideoSettings::default()
    })
}

/// Where each of `lines` is in `log`, which has them in this order.
fn in_order(log: &[String], lines: &[&str]) {
    let mut from = 0;
    for line in lines {
        let at = log[from..].iter().position(|logged| logged == line);
        let at = at.unwrap_or_else(|| panic!("no {line:?} from {from} on in {log:#?}"));
        from += at + 1;
    }
}

fn count(log: &[String], line: &str) -> usize {
    log.iter().filter(|logged| *logged == line).count()
}

// ─── In one session ──────────────────────────────────────────────

#[tokio::test]
async fn a_share_and_a_camera_are_sent_beside_the_microphone_over_no_more_than_four_transports() {
    let mut call = Call::new().await;
    call.share_and_camera().await;
    let (kinds, most) = {
        let state = call.servers.state();
        assert_eq!(state.transports.len(), transports::MAX_TRANSPORTS);
        let kinds = state.sources.values().map(|source| source.kind.clone());
        let mut kinds: Vec<_> = kinds.collect();
        kinds.sort();
        (kinds, state.most)
    };
    assert_eq!(kinds, ["Microphone", "Stream", "Webcam"]);
    assert_eq!(most, transports::MAX_TRANSPORTS);
    let log = call.servers.take_log();
    in_order(
        &log,
        &["op 8", "CreateTransport Send", "CreateSource Stream"],
    );
    in_order(&log, &["CreateTransport Send", "CreateSource Webcam"]);

    // Another of each needs the first one's place on the node: still four.
    for _ in 0..2 {
        call.forget_told();
        call.send(CallCommand::StopShare);
        call.send(CallCommand::StopCamera);
        call.send(CallCommand::StartShare(pattern(30)));
        call.send(CallCommand::StartCamera);
        call.until("both are live again", |state, told| {
            both_live(told) && state.pictures("Stream") > 3 && state.pictures("Webcam") > 6
        })
        .await;
    }
    assert_eq!(call.servers.state().most, transports::MAX_TRANSPORTS);

    call.servers.take_log();
    call.send(CallCommand::StopShare);
    call.send(CallCommand::StopCamera);
    call.until("both are off and off the node", |state, told| {
        both_off(told) && state.transports.len() == 2 && state.streams.is_empty()
    })
    .await;
    let log = call.servers.take_log();
    // The node has its closes before the backend has the stream back.
    in_order(&log, &["Close Stream", "CloseTransport", "op 11 k3"]);
    in_order(&log, &["Close Webcam", "CloseTransport"]);
    assert_eq!(call.notices(), []);
    let told = call.told.lock().unwrap().clone();
    assert_eq!(sending(&told), Some(&SendingStats::default()));
    call.leave().await;
}

#[tokio::test]
async fn a_call_that_sends_neither_asks_for_nothing_more_and_waits_for_no_other_time() {
    let mut call = Call::new().await;
    call.until("the microphone is sent", |state, _| {
        state.log.contains(&"SetSpeaking".into())
    })
    .await;
    call.go_on(Duration::from_millis(1_200)).await;
    let log = call.servers.take_log();
    let requests: Vec<&str> = log
        .iter()
        .map(String::as_str)
        .filter(|line| *line != "Sync")
        .collect();
    // The tone beeps: its speaking comes and goes.
    let (sent, rest) = requests.split_at(10);
    assert_eq!(
        sent,
        [
            "Identify",
            "SetCapabilities",
            "CreateTransport Receive",
            "Group",
            "ConnectTransport",
            "Group",
            "CreateTransport Send",
            "ConnectTransport",
            "CreateSource Microphone",
            "SetSpeaking",
        ]
    );
    assert!(rest.iter().all(|line| *line == "SetSpeaking"), "{rest:?}");
    let pending = call.voice.pending();
    for timer in [Timer::Share, Timer::Camera, Timer::Lists, Timer::Uplink] {
        assert_eq!(pending.get(timer), None, "{timer:?}");
    }
    let told = call
        .told
        .lock()
        .unwrap()
        .iter()
        .filter(|event| is_sending(event))
        .count();
    assert_eq!(told, 0);
    let took = call.leave().await;
    assert!(took < Duration::from_secs(1), "{took:?}");
    let log = call.servers.take_log();
    in_order(&log, &["CloseTransport", "CloseTransport", "op 5 out"]);
}

#[tokio::test]
async fn what_is_asked_for_before_the_call_can_send_is_done_once_it_can() {
    let mut call = Call::new().await;
    call.send(camera("synthetic"));
    call.send(CallCommand::StartShare(pattern(30)));
    call.send(CallCommand::PauseShare(true));
    call.send(CallCommand::StartCamera);
    call.send(CallCommand::StopCamera);
    call.send(CallCommand::PauseShare(false));
    call.until("the share is live", |state, told| {
        matches!(states(told).0, Some(ShareState::Live { paused: false, .. }))
            && state.pictures("Stream") > 3
    })
    .await;
    assert_eq!(call.notices(), []);
    assert_eq!(count(&call.servers.take_log(), "CreateSource Webcam"), 0);
    call.leave().await;
}

// ─── The voice session's life ────────────────────────────────────

#[tokio::test]
async fn a_resume_keeps_both_and_their_pictures_go_on_without_a_socket() {
    let mut call = Call::new().await;
    call.share_and_camera().await;
    let sources: Vec<u64> = call.servers.state().sources.keys().copied().collect();
    call.servers.take_log();
    call.forget_told();
    call.servers.cut_voice();
    let before = call.servers.state().pictures("Stream");
    call.until("pictures while there is no socket", |state, _| {
        state.voice.is_none() && state.pictures("Stream") > before + 3
    })
    .await;
    call.until("the session is resumed", |state, _| {
        state.log.contains(&"Resume".into())
    })
    .await;
    call.until_more_pictures().await;
    let log = call.servers.take_log();
    for made in [
        "CreateTransport Send",
        "CreateSource Stream",
        "CreateSource Webcam",
        "op 8",
    ] {
        assert_eq!(count(&log, made), 0, "{made}: {log:?}");
    }
    {
        let state = call.servers.state();
        assert_eq!(state.sources.keys().copied().collect::<Vec<_>>(), sources);
        assert_eq!(state.streams.keys().collect::<Vec<_>>(), ["k1"]);
    }
    let told = call.told.lock().unwrap().clone();
    assert_eq!(
        states(&told),
        (None, None),
        "nothing changed for the interface"
    );
    call.leave().await;
}

#[tokio::test]
async fn a_stop_without_a_socket_reaches_the_node_after_the_resume() {
    // Stopped before our side knows that the socket is gone, the closes are lost with it.
    for known in [true, false] {
        let mut call = Call::new().await;
        call.share_and_camera().await;
        call.servers.take_log();
        call.servers.cut_voice();
        while known && !call.voice.matcher.is_detached() {
            call.go_on(Duration::from_millis(10)).await;
        }
        call.send(CallCommand::StopShare);
        call.send(CallCommand::StopCamera);
        call.until("both are off the node", |state, told| {
            both_off(told) && state.sending_transports() == 1
        })
        .await;
        let log = call.servers.take_log();
        if known {
            in_order(&log, &["Resume", "Close Stream", "CloseTransport"]);
            in_order(&log, &["Resume", "Close Webcam", "CloseTransport"]);
        }
        // The backend has a socket of its own.
        in_order(
            &log,
            &["op 11 k1", "Resume", "CloseTransport", "CloseTransport"],
        );
        assert!(call.servers.state().streams.is_empty());
        call.leave().await;
    }
}

#[tokio::test]
async fn a_new_session_has_both_published_again_under_another_stream() {
    let mut call = Call::new().await;
    call.share_and_camera().await;
    call.servers.take_log();
    call.forget_told();
    call.servers.end_session();
    call.until("both are live in the new session", |state, told| {
        both_live(told)
            && state.log.contains(&"Identify".into())
            && state.pictures("Stream") > 3
            && state.pictures("Webcam") > 6
    })
    .await;
    let log = call.servers.take_log();
    in_order(&log, &["op 11 k1", "op 8", "CreateSource Stream"]);
    in_order(&log, &["Identify", "CreateSource Webcam"]);
    {
        let state = call.servers.state();
        assert_eq!(state.streams.keys().collect::<Vec<_>>(), ["k2"]);
        assert_eq!(state.transports.len(), transports::MAX_TRANSPORTS);
        assert_eq!(state.most, transports::MAX_TRANSPORTS);
    }
    assert_eq!(call.notices(), []);
    call.leave().await;
}

#[tokio::test]
async fn a_confirmed_move_ends_both_whichever_socket_tells_of_it_first() {
    for node_first in [false, true] {
        let mut call = Call::new().await;
        call.servers.state().node_moves_first = node_first;
        call.share_and_camera().await;
        call.servers.take_log();
        call.forget_told();
        call.send(CallCommand::SwitchChannelNamed("Attic".into()));
        call.until("both ended with the move", |state, told| {
            both_off(told) && state.channel == ATTIC && state.sending_transports() == 1
        })
        .await;
        // Why its sources closed is known: nothing is said of a server that ended them.
        call.go_on(Duration::from_millis(1_200)).await;
        assert_eq!(call.notices(), [], "the node first: {node_first}");
        let log = call.servers.take_log();
        assert_eq!(count(&log, "CloseTransport"), 2, "{log:?}");

        call.forget_told();
        call.send(CallCommand::StartShare(pattern(30)));
        call.send(CallCommand::StartCamera);
        call.until("both are live in the other channel", |state, told| {
            both_live(told) && state.pictures("Stream") > 3 && state.pictures("Webcam") > 6
        })
        .await;
        assert_eq!(call.servers.state().most, transports::MAX_TRANSPORTS);
        call.leave().await;
    }
}

#[tokio::test]
async fn a_move_the_backend_tells_of_while_the_node_is_out_of_reach_ends_both_at_once() {
    let mut call = Call::new().await;
    call.share_and_camera().await;
    call.servers.take_log();
    call.servers.state().refuses_voice = true;
    call.servers.cut_voice();
    while !call.voice.matcher.is_detached() {
        call.go_on(Duration::from_millis(10)).await;
    }
    // By a moderator.
    call.servers.state().move_us(ATTIC);
    call.until("both ended without the node", |_, told| both_off(told))
        .await;
    assert_eq!(count(&call.servers.take_log(), "Resume"), 0);
    call.servers.state().refuses_voice = false;
    call.until("the node has its transports back", |state, _| {
        state.sending_transports() == 1
    })
    .await;
    assert_eq!(call.notices(), []);
    call.leave().await;
}

#[tokio::test]
async fn a_refused_move_keeps_both() {
    let mut call = Call::new().await;
    call.servers.state().refuses_moves = true;
    call.share_and_camera().await;
    call.servers.take_log();
    call.forget_told();
    call.send(CallCommand::SwitchChannel(Snowflake::parse(ATTIC).unwrap()));
    call.until("the move is asked for", |state, _| {
        state.log.contains(&"op 5".into())
    })
    .await;
    call.until_more_pictures().await;
    let told = call.told.lock().unwrap().clone();
    assert_eq!(states(&told), (None, None));
    assert_eq!(
        call.servers.state().streams.keys().collect::<Vec<_>>(),
        ["k1"]
    );
    call.leave().await;
}

#[tokio::test]
async fn a_dead_path_of_the_share_begins_no_outage_of_the_call_and_is_said_when_one_ends() {
    let mut call = Call::new().await;
    call.share_and_camera().await;
    assert!(call.voice.outage.is_none(), "the call's own media flows");
    let sender = call.voice.sending.machines().0.sender().unwrap();
    let dead = Event::IceState(IceState::Disconnected);
    let dead = SendingInput::Share(ShareInput::Engine(sender, Box::new(dead)));
    call.voice.send(|sending, cx| sending.input(dead, cx));
    call.voice.settle_outage(&call.link);
    assert_eq!(call.voice.sending.out(), ["share"]);
    assert!(call.voice.outage.is_none(), "an outage began");
    assert_eq!(call.voice.pending().get(Timer::GiveUp), None);
    call.leave().await;
}

// ─── The keys and the uplink ─────────────────────────────────────

fn key(epoch: u8) -> SendingKey {
    SendingKey {
        format: 1,
        epoch,
        key: [epoch; KEY_LEN],
    }
}

#[tokio::test]
async fn a_new_key_reaches_both_engines_and_without_one_neither_sends() {
    let mut call = Call::new().await;
    call.share_and_camera().await;
    let old = call.voice.call.sending().0.unwrap().epoch;
    let new = old + 1;
    let asked = call.key_frames_asked();
    let effects = vec![Effect::SendingKey(Some(key(new))), Effect::SendKeyFrames];
    call.voice.apply_effects(effects).unwrap();
    call.until(
        "pictures of all three streams under the new key",
        |state, _| {
            let streams = [state.epochs("Stream"), state.epochs("Webcam")].concat();
            streams.len() == 3 && streams.iter().all(|epochs| epochs.last() == Some(&new))
        },
    )
    .await;
    for kind in ["Stream", "Webcam"] {
        for epochs in call.servers.state().epochs(kind) {
            assert!(epochs.is_sorted(), "{kind}: {epochs:?}");
            assert_eq!(epochs[0], old);
        }
    }

    // Viewers that hold the new key alone can begin at once. The engines report each second.
    call.go_on(Duration::from_millis(1_200)).await;
    let now = call.key_frames_asked();
    assert!(now.0 > asked.0 && now.1 > asked.1, "{asked:?} {now:?}");

    call.voice
        .apply_effects(vec![Effect::SendingKey(None)])
        .unwrap();
    // What was sealed before still arrives.
    call.go_on(Duration::from_millis(300)).await;
    let counts = |state: &State| (state.pictures("Stream"), state.pictures("Webcam"));
    let before = counts(&call.servers.state());
    call.go_on(Duration::from_millis(400)).await;
    assert_eq!(counts(&call.servers.state()), before, "sent without a key");
    call.voice
        .apply_effects(vec![Effect::SendingKey(Some(key(new)))])
        .unwrap();
    call.until_more_pictures().await;
    call.leave().await;
}

#[tokio::test]
async fn the_uplink_is_divided_anew_when_who_sends_or_the_limit_changes_and_by_the_engines_reports()
{
    let mut call = Call::new().await;
    call.send(camera("synthetic"));
    call.send(CallCommand::StartCamera);
    let caps = |told: &[CallEvent]| {
        let stats = sending(told)?;
        let cap = |sender: &Option<Box<crate::SenderStats>>| sender.as_ref()?.cap_bps;
        Some((cap(&stats.share), cap(&stats.camera)))
    };
    // It begins with both layers. The stand-in sends no feedback, so the engine goes on reporting
    // the estimate it began with: too little for the large layer. Nothing else has changed then.
    call.until("both layers are sent", |state, _| {
        let sent = state
            .node_of("Webcam")
            .map(|node| node.seen().ssrcs().len());
        sent == Some(2)
    })
    .await;
    call.until(
        "the engine sends the small layer alone by its report",
        |_, told| {
            let camera = sending(told).and_then(|stats| stats.camera.as_deref());
            camera.is_some_and(|camera| camera.shed && camera.width == Some(320))
                && caps(told) == Some((None, Some(300_000)))
        },
    )
    .await;
    call.send(CallCommand::StartShare(pattern(30)));
    call.until("a share beside it has a part", |_, told| {
        caps(told).is_some_and(|(share, camera)| share.is_some() && camera.is_some())
    })
    .await;
    call.send(CallCommand::SetVideo(VideoSettings {
        camera_device: Some("synthetic".into()),
        share_max_bitrate_kbps: 700,
        ..VideoSettings::default()
    }));
    call.until("the share is held to the person's limit", |_, told| {
        caps(told).is_some_and(|(share, _)| share == Some(700_000))
    })
    .await;
    call.forget_told();
    call.send(CallCommand::PauseShare(true));
    call.until("a paused share has none", |_, told| {
        caps(told).is_some_and(|(share, camera)| share.is_none() && camera.is_some())
    })
    .await;
    call.leave().await;
}

// ─── The event socket down ───────────────────────────────────────

#[tokio::test]
async fn a_stream_given_back_while_the_event_socket_is_down_is_given_back_when_it_is_up() {
    // Whether that it is down is known by then, or shows only when the request is refused.
    for known in [true, false] {
        let mut call = Call::new().await;
        call.share_and_camera().await;
        call.servers.take_log();
        call.servers.cut_events();
        call.until("the cut is noticed", |_, told| {
            let down = |event: &CallEvent| {
                matches!(
                    event,
                    CallEvent::EventsState {
                        connected: false,
                        ..
                    }
                )
            };
            told.iter().any(down)
        })
        .await;
        call.voice.sending.set_events_up(!known);
        call.send(CallCommand::StopShare);
        call.until("it is given back", |state, _| {
            state.log.contains(&"op 11 k1".into())
        })
        .await;
        let log = call.servers.take_log();
        in_order(&log, &["Close Stream", "op 11 k1"]);
        assert_eq!(count(&log, "op 11 k1"), 1);
        call.leave().await;
    }
}

// ─── Leaving ─────────────────────────────────────────────────────

/// Longer than a leave may wait for engines, by what a busy machine takes for the rest.
const LEAVE_LIMIT: Duration = Duration::from_millis(3_500);

#[tokio::test]
async fn a_leave_gives_the_stream_back_before_we_are_out_of_voice_and_closes_everything() {
    let mut call = Call::new().await;
    call.share_and_camera().await;
    call.servers.take_log();
    let took = call.leave().await;
    assert!(took < Duration::from_millis(1_500), "{took:?}");
    let log = call.servers.take_log();
    in_order(
        &log,
        &["Close Stream", "CloseTransport", "op 11 k1", "op 5 out"],
    );
    in_order(&log, &["Close Webcam", "CloseTransport", "op 5 out"]);
    assert_eq!(count(&log, "CloseTransport"), 4);
    assert!(call.servers.state().transports.is_empty());
    assert!(call.voice.sending.is_over(), "something is not closed");
    assert!(both_off(&call.told.lock().unwrap()));
}

#[tokio::test]
async fn a_leave_at_every_step_of_a_share_ends_within_its_limit_though_the_source_never_ends() {
    // What the node or the backend leaves unanswered, which is where the share stands then. The
    // camera is not asked for: its transport would be the one that is left unanswered.
    for at in [
        "",
        "op 8",
        "CreateTransport Send",
        "ConnectTransport",
        "CreateSource Stream",
    ] {
        let stuck = Arc::new(AtomicBool::new(false));
        let sides = Sides::with_share(share::tests::on_the_cpu(Some(stuck.clone())));
        let mut call = Call::with(sides, "", None).await;
        call.until("the session is ready and keyed", |state, _| {
            state.groups > 0
        })
        .await;
        if !at.is_empty() {
            call.servers.state().ignores.push(at);
        }
        call.servers.take_log();
        call.send(CallCommand::StartShare(pattern(30)));
        call.until(at, |state, told| match at {
            "" => matches!(states(told).0, Some(ShareState::Live { .. })),
            at => state.log.contains(&at.into()),
        })
        .await;
        let took = call.leave().await;
        assert!(took < LEAVE_LIMIT, "at {at:?}: {took:?}");
        if at.is_empty() {
            assert!(took >= CLOSE_WAIT, "it did not hang: {took:?}");
            assert!(!call.voice.sending.is_over());
        }
        assert!(
            matches!(states(&call.told.lock().unwrap()).0, Some(ShareState::Off)),
            "at {at:?}"
        );
        stuck.store(true, Ordering::SeqCst);
    }
}

// ─── Our own preview ─────────────────────────────────────────────

#[tokio::test]
async fn our_own_share_and_camera_are_shown_on_the_hosts_output_and_again_on_the_next() {
    let shown = media_tests::Host::default();
    let sides = Sides::on_the_cpu();
    let mut call = Call::with(sides, "--tone 440 --watch webcam", Some(&shown)).await;
    for source in [VideoSource::Screen, VideoSource::Camera] {
        call.send(CallCommand::SetPreview { source, on: true });
    }
    call.share_and_camera().await;
    let previews = |told: &[CallEvent]| {
        let preview = |state: Option<&ShareState>| match state {
            Some(ShareState::Live { preview, .. }) => *preview,
            _ => None,
        };
        let (share, camera) = states(told);
        preview(share).zip(preview(camera))
    };
    let output = AtomicUsize::new(1);
    let pictures = |_: &State, told: &[CallEvent]| {
        let rows = told.iter().rev().find_map(|event| match event {
            CallEvent::VideoStats(rows) => Some(rows),
            _ => None,
        });
        let (Some((share, camera)), Some(rows)) = (previews(told), rows) else {
            return false;
        };
        let has = |sink: SinkId| {
            let mut rows = rows.iter();
            rows.any(|row| row.sink == sink && row.client == 100 && row.frames_presented > 0)
        };
        has(share) && has(camera) && shown.pictures(output.load(Ordering::SeqCst)) > 0
    };
    call.until("both are shown", pictures).await;
    let first = previews(&call.told.lock().unwrap()).unwrap();
    assert!(first.0.0 >= 1 << 32 && first.1.0 >= 1 << 32 && first.0 != first.1);

    call.forget_told();
    output.store(2, Ordering::SeqCst);
    call.send(CallCommand::RestartVideo);
    call.until("both are shown on the next output", pictures)
        .await;
    let second = previews(&call.told.lock().unwrap()).unwrap();
    assert!(second.0 > first.1.max(first.0) && second.1 > first.1.max(first.0));

    // A decoder that lost its way is answered by our own engine.
    // The one a new preview asks for is in the reports by then.
    call.go_on(Duration::from_millis(1_200)).await;
    let before = call.key_frames_asked().0;
    let news = crate::media::PreviewNews::KeyFrameWanted(second.0);
    call.voice
        .send(|sending, cx| sending.preview_news(news, cx));
    call.go_on(Duration::from_millis(1_500)).await;
    assert_eq!(call.key_frames_asked().0, before + 1);

    call.forget_told();
    let source = VideoSource::Screen;
    call.send(CallCommand::SetPreview { source, on: false });
    call.until("the share is no longer shown", |_, told| {
        matches!(states(told).0, Some(ShareState::Live { preview: None, .. }))
    })
    .await;
    call.leave().await;
}
