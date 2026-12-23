// Joins from the event socket's Ready to a call that is on, against an event server and a voice
// node of the test's own on this machine: what they are told and in which order, and what the
// microphone and the video are made with. The devices are the made-up ones and the GPU's answer is
// the test's: nothing of the machine's is opened. The node's transports lead to a port nobody
// answers on, so no media crosses the network here.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use futures_util::{SinkExt, StreamExt};
use pylon_media::video::decode::probe_software;
use pylon_voice_audio::{ChainReport, TEST_TONE};
use tokio::{
    net::TcpListener,
    sync::mpsc::{UnboundedSender, unbounded_channel},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, accept_async,
    tungstenite::{
        Message,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

use super::*;
use crate::{
    auth::AuthTiming,
    media::tests::{self as media_tests, Feeds, node_consumer, node_transport},
};

const ME: &str = "100";
const LOBBY: &str = "383686472366030848";
const SHARE: &str = "200:3:screen";

/// How long a test waits for what must come.
const WAIT: Duration = Duration::from_secs(10);

/// Something a server does only once it is open.
#[derive(Clone)]
struct Gate(Arc<watch::Sender<bool>>);

impl Gate {
    fn new(open: bool) -> Self {
        Self(Arc::new(watch::channel(open).0))
    }

    fn open(&self) {
        self.0.send_replace(true);
    }

    fn shut(&self) {
        self.0.send_replace(false);
    }

    async fn passed(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

/// The event server and the voice node of a join.
struct Servers {
    ws_url: String,
    /// The ops the event socket got, without Identify and heartbeats.
    ops: UnboundedReceiver<Value>,
    /// What the node got, over every session; `"dialed"` for each connection before it is taken.
    asked: UnboundedReceiver<Value>,
    /// To the client on the node's current session.
    node: Arc<Mutex<Option<UnboundedSender<Message>>>>,
    /// The event server says Ready.
    ready: Gate,
    /// It mints tickets.
    ticket: Gate,
    /// The node takes connections.
    dial: Gate,
    /// The node founds the call's group with us when we ask to join it.
    found: Gate,
}

impl Servers {
    /// With every gate open but the group's, and `sources` in the channel.
    async fn start(sources: Vec<Value>) -> Servers {
        let (ready, ticket, dial) = (Gate::new(true), Gate::new(true), Gate::new(true));
        let found = Gate::new(false);
        let (asked_tx, asked) = unbounded_channel();
        let node = Arc::new(Mutex::new(None));
        let voice = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", voice.local_addr().unwrap());
        tokio::spawn({
            let (dial, found, node) = (dial.clone(), found.clone(), Arc::clone(&node));
            async move {
                while let Ok((stream, _)) = voice.accept().await {
                    let _ = asked_tx.send(json!("dialed"));
                    dial.passed().await;
                    let ws = accept_async(MaybeTlsStream::Plain(stream)).await.unwrap();
                    let (tx, rx) = unbounded_channel();
                    *node.lock().unwrap() = Some(tx.clone());
                    let session = node_session(
                        ws,
                        (tx, rx),
                        asked_tx.clone(),
                        sources.clone(),
                        found.clone(),
                    );
                    tokio::spawn(session);
                }
            }
        });
        let (ops_tx, ops) = unbounded_channel();
        let events = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_url = format!("ws://{}/ws?v=1", events.local_addr().unwrap());
        tokio::spawn({
            let (ready, ticket) = (ready.clone(), ticket.clone());
            async move {
                while let Ok((stream, _)) = events.accept().await {
                    let ws = accept_async(MaybeTlsStream::Plain(stream)).await.unwrap();
                    tokio::spawn(event_session(
                        ws,
                        ops_tx.clone(),
                        endpoint.clone(),
                        ready.clone(),
                        ticket.clone(),
                    ));
                }
            }
        });
        Servers {
            ws_url,
            ops,
            asked,
            node,
            ready,
            ticket,
            dial,
            found,
        }
    }

    /// Our end of the event socket and the account on it, its commands coming from `commands`.
    fn link(&self, commands: UnboundedReceiver<CallCommand>) -> (Link, AccountSession) {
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
        config.ws_url = self.ws_url.clone();
        let link = Link {
            events: EventBus::start(tls, account.clone(), config),
            proactive_refresh: None,
            voice: None,
            voice_heard: Heard::now(),
            media: None,
            mic: None,
            device: None,
            speaking: None,
            commands: Commands::new(Some(commands)),
            interrupt: never_interrupted(),
            stop_at: None,
            nonces: 0,
            declared: false,
        };
        (link, account)
    }

    /// The next op the event socket got.
    async fn op(&mut self) -> Value {
        timeout(WAIT, self.ops.recv())
            .await
            .expect("the event server was sent nothing more")
            .unwrap()
    }

    /// The body of the next request named `name` the node gets, those before it passed over.
    async fn request(&mut self, name: &str) -> Value {
        let found = async {
            loop {
                let asked = self.asked.recv().await.unwrap();
                if asked == json!(name) {
                    return asked;
                }
                if let Some(body) = asked.get(name) {
                    return body.clone();
                }
            }
        };
        timeout(WAIT, found)
            .await
            .unwrap_or_else(|_| panic!("the node was sent no {name}"))
    }

    /// Whether the node is asked to let a video sink flow within `within`.
    async fn a_sink_is_let_flow(&mut self, within: Duration) -> bool {
        let found = async {
            loop {
                let sink = self.request("ConfigureSink").await;
                if sink["paused"] == json!(false) {
                    return;
                }
            }
        };
        timeout(within, found).await.is_ok()
    }

    fn close_session(&self, code: u16) {
        let node = self.node.lock().unwrap();
        let close = Message::Close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: "".into(),
        }));
        node.as_ref().unwrap().send(close).unwrap();
    }
}

/// An interrupt that never comes.
fn never_interrupted() -> watch::Receiver<bool> {
    watch::channel(false).1
}

/// One connection of the event server.
async fn event_session(
    ws: Ws,
    ops: UnboundedSender<Value>,
    endpoint: String,
    ready: Gate,
    ticket: Gate,
) {
    let (mut out, mut into) = ws.split();
    let (tx, mut rx) = unbounded_channel::<Value>();
    let writing = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if out.send(Message::text(frame.to_string())).await.is_err() {
                return;
            }
        }
    });
    let mut in_voice = false;
    while let Some(Ok(Message::Text(text))) = into.next().await {
        let frame: Value = serde_json::from_str(&text).unwrap();
        let what = frame["op"].as_u64().unwrap() as u32;
        if matches!(what, op::IDENTIFY | op::HEARTBEAT) {
            if what == op::IDENTIFY {
                let _ = tx.send(json!({ "op": op::IDENTIFIED, "data": {
                    "session_id": "3001", "resumed": false, "heartbeat_interval_ms": 10_000,
                }}));
                let (ready, tx) = (ready.clone(), tx.clone());
                tokio::spawn(async move {
                    ready.passed().await;
                    let _ = tx.send(json!({ "op": op::DISPATCH, "seq": 1, "event": "Ready", "data": {
                        "clients": [{ "id": ME, "name": "alice" }, { "id": "200", "name": "bob" }],
                        "voice_states": [],
                        "channels": [{ "id": LOBBY, "name": "Lobby", "type": "voice" }],
                    }}));
                });
            }
            continue;
        }
        let _ = ops.send(frame.clone());
        let joins = what == op::VOICE_STATE_UPDATE && !frame["data"]["channel_id"].is_null();
        if joins && !in_voice || what == op::REQUEST_VOICE_TICKET {
            let (ticket, tx, endpoint) = (ticket.clone(), tx.clone(), endpoint.clone());
            let nonce = frame["nonce"].clone();
            tokio::spawn(async move {
                ticket.passed().await;
                let _ = tx.send(json!({ "op": op::VOICE_TICKET, "nonce": nonce, "data": {
                    "ticket": "t", "voice_endpoint": endpoint,
                }}));
            });
        }
        in_voice |= joins;
        if what == op::VOICE_STATE_UPDATE && !joins {
            in_voice = false;
            let _ = tx.send(
                json!({ "op": op::DISPATCH, "seq": 2, "event": "VoiceStateUpdate", "data": {
                    "client_id": ME, "channel_id": null, "self_mute": false, "self_deaf": false,
                    "server_mute": false, "server_deaf": false, "connected": false,
                }}),
            );
        }
        if what == op::WATCH_STREAM {
            let _ = tx.send(
                json!({ "op": op::STREAM_WATCHING, "nonce": frame["nonce"], "data": {
                    "stream_key": frame["data"]["stream_key"],
                }}),
            );
        }
    }
    // The client closed it: the socket goes with both of its halves.
    writing.abort();
}

/// One session of the voice node, which answers every request.
async fn node_session(
    ws: Ws,
    (tx, mut rx): (UnboundedSender<Message>, UnboundedReceiver<Message>),
    asked: UnboundedSender<Value>,
    sources: Vec<Value>,
    found: Gate,
) {
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let (mut out, mut into) = ws.split();
    tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            if out.send(message).await.is_err() {
                return;
            }
        }
    });
    let seq = Arc::new(AtomicUsize::new(1));
    let stream = tx.clone();
    let say = move |ev: Value| {
        let seq = seq.fetch_add(1, Ordering::SeqCst);
        let _ = stream.send(Message::text(json!({ "seq": seq, "ev": ev }).to_string()));
    };
    let mut ssrc = 1000;
    // The node gives each group it founds an id of its own.
    static GROUPS: AtomicUsize = AtomicUsize::new(0);
    while let Some(Ok(Message::Text(text))) = into.next().await {
        let request: Value = serde_json::from_str(&text).unwrap();
        let _ = asked.send(request.clone());
        let (name, body) = request.as_object().unwrap().iter().next().unwrap();
        match name.as_str() {
            "Identify" => {
                let router = include_str!("../../testdata/router-rtp-capabilities-dev-node.json");
                let router: Value = serde_json::from_str(router).unwrap();
                // The handshake frame has no place in the session's stream.
                let started = json!({ "ev": { "Session": { "id": "9", "resume_token": "x" } } });
                let _ = tx.send(Message::text(started.to_string()));
                say(json!({ "RoutingParams": { "router_capabilities": router } }));
            }
            "SetCapabilities" => say(json!({ "Channel": {
                "channel_id": LOBBY, "clients": ["200"], "sources": sources, "speakers": [],
                "group": { "ciphersuite": 1, "external_sender": external_sender(), "format": 1 },
            }})),
            "Sync" => say(json!({ "Done": { "callback": body["callback"] } })),
            "CreateTransport" => say(json!({ "Transport": {
                "transport": body["new_transport"], "parameters": node_transport(port),
            }})),
            "RestartIce" => say(json!({ "IceRestarted": {
                "transport": body["transport"],
                "ice_parameters": node_transport(port)["ice_parameters"],
            }})),
            "ConnectTransport" => {
                say(json!({ "TransportConnected": { "transport": body["transport"] } }));
            }
            "CloseTransport" => {
                say(json!({ "TransportClosed": { "transport": body["transport"] } }));
            }
            "CreateSource" => say(json!({ "Source": {
                "node": body["new_node"], "kind": { "type": "Microphone" },
            }})),
            "CreateSink" => {
                ssrc += 2;
                say(json!({ "Sink": {
                    "node": body["new_node"], "rtp_parameters": node_consumer(false, ssrc),
                }}));
            }
            "Group" if body.get("KeyPackage").is_some() => {
                let (found, say) = (found.clone(), say.clone());
                tokio::spawn(async move {
                    found.passed().await;
                    let id = base64(&GROUPS.fetch_add(1, Ordering::SeqCst).to_be_bytes());
                    say(json!({ "Group": { "CreateGroup": { "group_id": id } } }));
                });
            }
            _ => {}
        }
    }
}

/// The sender the node's proposals come from, as the channel's group parameters name it: an MLS
/// `ExternalSender` with a key nobody signs with here and a basic credential.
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
        let bits = (0..3).fold(0, |bits, n| {
            bits << 8 | u32::from(*chunk.get(n).unwrap_or(&0))
        });
        for n in 0..4 {
            text.push(match n <= chunk.len() {
                true => DIGITS[(bits >> (18 - 6 * n)) as usize & 63] as char,
                false => '=',
            });
        }
    }
    text
}

fn webcam() -> Value {
    json!({ "node": "a:2", "owner": "200", "kind": { "type": "Webcam", "attr": { "codec": "Vp9" } } })
}

/// The arguments of a join into the lobby, with `more` of them.
fn args(more: &str) -> Join {
    let words = format!("join --host localhost --user alice --channel Lobby {more}");
    match crate::args::parse(words.split_whitespace().map(String::from)) {
        Ok(crate::args::Command::Join(join)) => join,
        _ => panic!("the join's arguments did not parse: {words}"),
    }
}

/// A host that shows nothing, on the made-up devices. A GPU that is asked anything fails the test.
fn host() -> Host {
    Host {
        video_output: None,
        video_device: None,
        events: None,
        settings_path: None,
        start_muted: false,
        start_deafened: false,
        machine: Machine {
            audio: AudioBackend::Test,
            ask_gpu: Box::new(|adapter| panic!("{adapter} was asked what it decodes")),
            feeds: None,
        },
    }
}

/// The answer of a machine whose GPU has no driver that decodes, and makes no surface.
fn no_surfaces() -> GpuAnswer {
    GpuAnswer {
        probe: Some(DecodeProbe {
            surfaces: false,
            ..probe_software()
        }),
        error: Some("no VA display".into()),
    }
}

fn me() -> Snowflake {
    Snowflake::parse(ME).unwrap()
}

/// `enter` as `session` calls it, once the event socket is ready.
async fn entered(link: &mut Link, account: AccountSession, args: &Join, host: Host) -> Entered {
    let ready = timeout(WAIT, link.ready()).await.unwrap().unwrap().unwrap();
    let channel = find_callable_channel(&ready.channels, &args.channel).unwrap();
    let tls = net::tls_config();
    let me = me();
    let entering = enter(link, &tls, account, &ready, &me, channel, args, host);
    timeout(WAIT, entering)
        .await
        .unwrap()
        .unwrap()
        .expect("the join was stopped")
}

type Entered = (VoiceSession, VoiceTicket);

// ─── What is decoded, and who is asked ───────────────────────────

#[tokio::test]
async fn an_output_without_a_gpu_states_the_software_codecs_asks_no_gpu_and_shows_a_watched_webcam()
{
    let mut servers = Servers::start(vec![webcam()]).await;
    servers.found.open();
    let (commands, received) = unbounded_channel();
    let (link, account) = servers.link(received);
    let shown = media_tests::Host::default();
    let said = Arc::clone(&shown.said);
    let feeds = Feeds::default();
    let asked = Arc::new(AtomicUsize::new(0));
    let asks = Arc::clone(&asked);
    let mut host = host();
    host.video_device = Some(VideoDevice::SoftwareOnly);
    host.video_output = Some(shown.builder());
    host.events = Some(Arc::new(move |event| said.lock().unwrap().push(event)));
    host.machine.feeds = Some(Arc::clone(&feeds));
    host.machine.ask_gpu = Box::new(move |_| {
        asks.fetch_add(1, Ordering::SeqCst);
        no_surfaces()
    });
    let (tls, args, me) = (net::tls_config(), args("--watch webcam"), me());
    let joined = stay(link, &tls, account, &args, &me, host);
    let watching = async {
        let stated = servers.request("SetCapabilities").await;
        let mut codecs: Vec<&str> = stated["capabilities"]["codecs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(video_caps::received_name)
            .collect();
        codecs.sort_unstable();
        assert_eq!(codecs, ["AV1", "H264", "H264High", "VP9"]);
        let sink = loop {
            let of = |event: &CallEvent| match event {
                CallEvent::VideoSinkAdded { sink, .. } => Some(*sink),
                _ => None,
            };
            if let Some(sink) = shown.said.lock().unwrap().iter().find_map(of) {
                break sink;
            }
            sleep(Duration::from_millis(5)).await;
        };
        tokio::task::spawn_blocking(move || media_tests::feed(&feeds, sink, 5))
            .await
            .unwrap();
        while shown.pictures(1) == 0 {
            sleep(Duration::from_millis(5)).await;
        }
        commands.send(CallCommand::Leave).unwrap();
    };
    let (outcome, watched) = tokio::join!(joined, timeout(WAIT, watching));
    watched.expect("the webcam was not shown");
    outcome.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 0, "a GPU was asked");
    assert_eq!(shown.asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_adapter_the_host_shows_video_from_is_the_one_asked_and_without_one_the_arguments_or_the_systems()
 {
    let named = |name: &str| DecodeAdapter::Named(name.into());
    for (device, more, wanted) in [
        (None, "", DecodeAdapter::System),
        (None, "--decode-adapter first", named("first")),
        (Some(named("second")), "", named("second")),
        (
            Some(named("second")),
            "--decode-adapter first",
            named("second"),
        ),
        (
            Some(DecodeAdapter::Luid(1, 2)),
            "",
            DecodeAdapter::Luid(1, 2),
        ),
    ] {
        let servers = Servers::start(Vec::new()).await;
        let (_commands, received) = unbounded_channel();
        let (mut link, account) = servers.link(received);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let asks = Arc::clone(&asked);
        let mut host = host();
        host.video_device = device.map(VideoDevice::Adapter);
        host.machine.ask_gpu = Box::new(move |adapter| {
            asks.lock().unwrap().push(adapter.clone());
            no_surfaces()
        });
        let args = args(&format!("--watch webcam {more}"));
        let (voice, _ticket) = entered(&mut link, account, &args, host).await;
        assert_eq!(*asked.lock().unwrap(), [wanted]);
        drop(voice);
        link.events.close(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_gpu_that_answers_after_4_s_stops_no_heartbeat_and_the_join_goes_on_when_it_does() {
    let mut servers = Servers::start(Vec::new()).await;
    let (commands, received) = unbounded_channel();
    let (link, account) = servers.link(received);
    let beats = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&beats);
    let events: CallEventSink = Arc::new(move |event| {
        if matches!(event, CallEvent::SessionHeartbeat) {
            sink.lock().unwrap().push(StdInstant::now());
        }
    });
    let waited = Arc::new(Mutex::new(None));
    let wait = Arc::clone(&waited);
    let mut host = host();
    host.events = Some(Arc::clone(&events));
    host.machine.ask_gpu = Box::new(move |_| {
        let from = StdInstant::now();
        std::thread::sleep(Duration::from_secs(4));
        *wait.lock().unwrap() = Some((from, StdInstant::now()));
        no_surfaces()
    });
    let (tls, args, me) = (net::tls_config(), args("--watch webcam"), me());
    let joined = stay(link, &tls, account, &args, &me, host);
    let joined = crate::with_session_heartbeat(Some(events), joined);
    let goes_on = async {
        servers.request("SetCapabilities").await;
        commands.send(CallCommand::Leave).unwrap();
    };
    let (outcome, ()) = tokio::join!(joined, goes_on);
    outcome.unwrap();
    let (from, to) = waited.lock().unwrap().expect("the GPU was not asked");
    let beats = beats.lock().unwrap();
    let during = beats.iter().filter(|at| (from..to).contains(*at)).count();
    assert!(during >= 3, "{during} heartbeats while the GPU was asked");
}

// ─── Muted and deafened from the start ───────────────────────────

/// The microphone chain's reports until one says `enough`: blocks handed to the encoder and blocks
/// held back, over all of them.
async fn blocks(
    notes: &mut UnboundedReceiver<AudioEvent>,
    enough: impl Fn(&ChainReport) -> bool,
) -> (u64, u64) {
    let (mut sent, mut held) = (0, 0);
    let read = async {
        while let Some(note) = notes.recv().await {
            if let AudioEvent::Chain(report) = note {
                sent += u64::from(report.blocks_sent);
                held += u64::from(report.blocks_held);
                if enough(&report) {
                    return;
                }
            }
        }
    };
    timeout(WAIT, read)
        .await
        .expect("the microphone chain did not get there");
    (sent, held)
}

/// A join whose microphone is a device with a steady tone, and which declares `declared` (muted,
/// deafened) as it begins: nothing of the tone is handed on or let out before the command `heard`,
/// though all else the session needs to send it is there, nor after the command `silent`.
async fn silent_until_heard(
    muted: bool,
    deafened: bool,
    declared: Value,
    [heard, silent]: [CallCommand; 2],
) {
    let mut servers = Servers::start(Vec::new()).await;
    servers.found.open();
    let (commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let mut host = host();
    host.start_muted = muted;
    host.start_deafened = deafened;
    let args = args(&format!("--mic {TEST_TONE} --echo-cancellation off"));
    let (mut voice, ticket) = entered(&mut link, account, &args, host).await;
    let state = |op: Value| {
        assert_eq!(op["op"], op::VOICE_STATE_UPDATE);
        json!([op["data"]["self_mute"], op["data"]["self_deaf"]])
    };
    assert_eq!(state(servers.op().await), declared);
    let mut notes = link.device.take().unwrap();
    // The microphone's session is there before there is a transport to open it on, and knows.
    assert!(voice.mic.as_ref().unwrap().held(), "the microphone is live");

    // The session opens, is keyed, gets its transport and its source, and the source is started.
    voice.open_session(&mut link, ticket).await.unwrap();
    let live = async {
        servers.request("CreateSource").await;
        servers.request("SetSpeaking").await;
    };
    tokio::select! {
        ended = voice.run(&mut link, None) => panic!("the call ended: {ended:?}"),
        () = live => {}
    }
    assert!(voice.mic.as_ref().unwrap().is_live());
    assert!(voice.mic.as_ref().unwrap().held(), "the microphone is live");
    let (sent, held) = blocks(&mut notes, |report| report.blocks_held > 0).await;
    assert_eq!(sent, 0, "blocks of the microphone handed to its encoder");
    assert!(held > 0);

    commands.send(heard).unwrap();
    let said = tokio::select! {
        ended = voice.run(&mut link, None) => panic!("the call ended: {ended:?}"),
        op = servers.op() => op,
    };
    assert_eq!(state(said), json!([false, false]));
    assert!(!voice.mic.as_ref().unwrap().held(), "still held back");
    blocks(&mut notes, |report| report.blocks_sent > 0).await;

    commands.send(silent).unwrap();
    let said = tokio::select! {
        ended = voice.run(&mut link, None) => panic!("the call ended: {ended:?}"),
        op = servers.op() => op,
    };
    assert_eq!(state(said), declared);
    assert!(voice.mic.as_ref().unwrap().held(), "the microphone is live");
    blocks(&mut notes, |report| report.blocks_sent == 0).await;
    voice.shutdown(&mut link).await;
    link.events.close(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn a_join_that_starts_muted_says_so_first_and_hands_no_block_of_the_microphone_on_before_the_unmute()
 {
    let commands = [CallCommand::SetMuted(false), CallCommand::SetMuted(true)];
    silent_until_heard(true, false, json!([true, false]), commands).await;
}

#[tokio::test]
async fn a_join_that_starts_deafened_says_so_first_and_its_microphone_is_silent_until_it_hears_again()
 {
    let commands = [
        CallCommand::SetDeafened(false),
        CallCommand::SetDeafened(true),
    ];
    silent_until_heard(false, true, json!([false, true]), commands).await;
}

// ─── Commands that come early ────────────────────────────────────

#[tokio::test]
async fn commands_sent_while_the_join_waits_are_acted_on_after_it_in_the_order_sent() {
    let mut servers = Servers::start(Vec::new()).await;
    servers.ticket.shut();
    servers.dial.shut();
    let settings = std::env::temp_dir().join(format!(
        "pylon-early-commands-{}-{}.json",
        std::process::id(),
        unix_now_ms()
    ));
    let (commands, received) = unbounded_channel();
    let (link, account) = servers.link(received);
    let mut host = host();
    host.settings_path = Some(settings.clone());
    let key: StreamKey = serde_json::from_value(json!(SHARE)).unwrap();
    let (tls, args, me) = (net::tls_config(), args(""), me());
    let joined = stay(link, &tls, account, &args, &me, host);
    let send = |command| commands.send(command).unwrap();
    let early = async {
        // While the event socket gets ready: it may be sent before the Ready is read.
        send(CallCommand::SetMasterVolume(0.3));
        let join = servers.op().await;
        assert_eq!(join["data"]["self_mute"], false);
        // While the ticket is waited for.
        send(CallCommand::SetMuted(true));
        send(CallCommand::SetMasterVolume(0.7));
        sleep(Duration::from_millis(100)).await;
        servers.ticket.open();
        // While the voice socket is opened.
        servers.request("dialed").await;
        send(CallCommand::WatchStream(key));
        send(CallCommand::SetMuted(false));
        sleep(Duration::from_millis(100)).await;
        servers.dial.open();
        let (mute, watch, unmute) = (servers.op().await, servers.op().await, servers.op().await);
        assert_eq!(mute["op"], op::VOICE_STATE_UPDATE);
        assert_eq!(mute["data"]["self_mute"], true);
        assert_eq!(watch["op"], op::WATCH_STREAM);
        assert_eq!(watch["data"]["stream_key"], SHARE);
        assert_eq!(unmute["op"], op::VOICE_STATE_UPDATE);
        assert_eq!(unmute["data"]["self_mute"], false);
        send(CallCommand::Leave);
    };
    tokio::select! {
        ended = joined => panic!("the call ended: {ended:?}"),
        () = async { early.await; } => {}
    }
    let saved = NativeSettings::load(&settings).unwrap();
    let _ = std::fs::remove_file(&settings);
    assert!((saved.audio.master_volume - 0.7).abs() < 1e-6);
}

/// How long a join goes on after a `Leave` sent once `there` is reached.
async fn leaves(servers: Servers, there: impl AsyncFnOnce(&mut Servers)) -> Duration {
    let mut servers = servers;
    let (commands, received) = unbounded_channel();
    let (link, account) = servers.link(received);
    let (tls, args, me) = (net::tls_config(), args(""), me());
    let joined = stay(link, &tls, account, &args, &me, host());
    let left = Mutex::new(None);
    let leave = async {
        there(&mut servers).await;
        *left.lock().unwrap() = Some(StdInstant::now());
        commands.send(CallCommand::SetMuted(true)).unwrap();
        commands.send(CallCommand::Leave).unwrap();
        // The servers stay until the join has ended.
        pending::<()>().await;
    };
    let outcome = timeout(Duration::from_secs(4), async {
        tokio::select! {
            outcome = joined => outcome,
            () = leave => unreachable!(),
        }
    });
    let outcome = outcome.await.expect("the join went on for 4 s");
    outcome.expect("a leave is no error");
    let left = left.lock().unwrap().unwrap();
    left.elapsed()
}

#[tokio::test]
async fn a_leave_during_the_wait_for_the_event_socket_ends_the_join_within_a_second() {
    let servers = Servers::start(Vec::new()).await;
    servers.ready.shut();
    let took = leaves(servers, async |_| sleep(Duration::from_millis(200)).await).await;
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[tokio::test]
async fn a_leave_during_the_wait_for_a_ticket_ends_the_join_within_a_second() {
    let servers = Servers::start(Vec::new()).await;
    servers.ticket.shut();
    let took = leaves(servers, async |servers| {
        servers.op().await;
        sleep(Duration::from_millis(100)).await;
    })
    .await;
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[tokio::test]
async fn a_leave_during_the_connect_to_the_node_ends_the_join_within_a_second() {
    let servers = Servers::start(Vec::new()).await;
    servers.dial.shut();
    let took = leaves(servers, async |servers| {
        servers.request("dialed").await;
        sleep(Duration::from_millis(100)).await;
    })
    .await;
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[tokio::test]
async fn a_leave_during_the_login_ends_the_join_within_a_second() {
    // Accepts and never answers.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut args = args("");
    args.host = silent.local_addr().unwrap().to_string();
    let (commands, received) = unbounded_channel();
    let hooks = CallHooks {
        commands: Some(received),
        quiet_stdout: true,
        ..CallHooks::default()
    };
    let joining = join_with_credential(args, AuthCredential::Password("p".into()), hooks);
    let leave = async {
        sleep(Duration::from_millis(200)).await;
        commands.send(CallCommand::Leave).unwrap();
    };
    let ended = async { tokio::join!(joining, leave).0 };
    let ended = timeout(Duration::from_millis(1_200), ended).await;
    assert_eq!(ended, Ok(Ok(())), "the login went on");
}

// ─── Video and the keys ──────────────────────────────────────────

/// A join that watches webcams, on an output without a GPU.
async fn watches_a_webcam(servers: &Servers) -> (UnboundedSender<CallCommand>, Link, Entered) {
    let (commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let mut host = host();
    host.video_device = Some(VideoDevice::SoftwareOnly);
    host.video_output = Some(media_tests::Host::default().builder());
    host.machine.ask_gpu = Box::new(|_| GpuAnswer {
        probe: Some(probe_software()),
        error: None,
    });
    let entered = entered(&mut link, account, &args("--watch webcam"), host).await;
    (commands, link, entered)
}

#[tokio::test]
async fn a_video_sink_is_let_flow_only_once_the_group_has_us_in_it() {
    let mut servers = Servers::start(vec![webcam()]).await;
    let (_commands, mut link, (mut voice, ticket)) = watches_a_webcam(&servers).await;
    let watched = async {
        servers.request("CreateSink").await;
        assert!(
            !servers.a_sink_is_let_flow(Duration::from_millis(500)).await,
            "a sink was let flow before we had a key"
        );
        servers.found.open();
        assert!(servers.a_sink_is_let_flow(WAIT).await);
    };
    tokio::select! {
        ended = voice.hold(&mut link, ticket, None) => panic!("the call ended: {ended:?}"),
        () = watched => {}
    }
}

#[tokio::test]
async fn in_a_session_that_replaces_another_a_video_sink_is_let_flow_only_once_the_group_has_us_in_it_again()
 {
    let mut servers = Servers::start(vec![webcam()]).await;
    servers.found.open();
    let (_commands, mut link, (mut voice, ticket)) = watches_a_webcam(&servers).await;
    let watched = async {
        assert!(servers.a_sink_is_let_flow(WAIT).await);
        // The node ends the session: whoever is still there sends under keys made without us
        // until we are back in the group.
        servers.found.shut();
        servers.close_session(4008);
        servers.request("CreateSink").await;
        assert!(
            !servers.a_sink_is_let_flow(Duration::from_millis(500)).await,
            "a sink was let flow before we had the group's key"
        );
        servers.found.open();
        assert!(servers.a_sink_is_let_flow(WAIT).await);
    };
    tokio::select! {
        ended = voice.hold(&mut link, ticket, None) => panic!("the call ended: {ended:?}"),
        () = watched => {}
    }
}

// ─── A network that comes back ───────────────────────────────────

#[tokio::test]
async fn the_network_coming_back_restarts_ice_on_the_connected_transports_of_a_ready_session() {
    let mut servers = Servers::start(Vec::new()).await;
    servers.found.open();
    let (_commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let tone = args("--tone 440");
    let (mut voice, ticket) = entered(&mut link, account, &tone, host()).await;
    voice.open_session(&mut link, ticket).await.unwrap();
    tokio::select! {
        ended = voice.run(&mut link, None) => panic!("the call ended: {ended:?}"),
        _ = async { servers.request("CreateSource").await; servers.request("SetSpeaking").await } => {}
    }
    let (receive, path) = voice.media.path();
    path.connected();
    let (send, path) = voice.mic.as_mut().unwrap().path();
    path.connected();
    // Called by itself: nobody answers on these transports, and the call's own loop would find
    // them dead before long and restart them for that.
    voice.on_network_online(&mut link).await.unwrap();
    let mut restarted = [
        servers.request("RestartIce").await,
        servers.request("RestartIce").await,
    ];
    restarted.sort_by_key(|request| request["transport"].as_u64());
    let mut transports = [receive.unwrap(), send.unwrap()];
    transports.sort();
    assert_eq!(restarted, transports.map(|id| json!({ "transport": id })));
    voice.shutdown(&mut link).await;
    link.events.close(Duration::from_millis(100)).await;
}
