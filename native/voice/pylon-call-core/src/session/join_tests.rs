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
use pylon_voice_audio::{AudioConfig, ChainReport, TEST_TONE};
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
    node_url: String,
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
        let node_url = endpoint.clone();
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
            node_url,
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
        let link = Link::new(
            EventBus::start(tls, account.clone(), config),
            None,
            Directory::new("localhost"),
            Commands::new(Some(commands)),
        );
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
        // Omitting `channel_id` updates mute/deafen flags without leaving the channel.
        let leaves = frame["data"].get("channel_id") == Some(&Value::Null);
        if what == op::VOICE_STATE_UPDATE && leaves {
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
                    "node": body["new_node"], "rtp_parameters": node_consumer(body.to_string().contains("\"a:1\""), ssrc),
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
            devices_fail: false,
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
    let channel = link.directory.find_callable_channel(&args.channel).unwrap();
    let tls = net::tls_config();
    let me = me();
    let entering = enter(link, &tls, account, &ready, &me, &channel, args, host);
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
    let saved = <NativeSettings as crate::settings::SettingsFile>::load(&settings).unwrap();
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
#[tokio::test]
async fn mute_and_deafen_commands_received_before_ready_apply_to_initial_join_op5() {
    let mut servers = Servers::start(Vec::new()).await;
    servers.ready.shut();
    let (commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let join_args = args("--tone 440");
    let tls = net::tls_config();
    let me_id = me();

    commands.send(CallCommand::SetMuted(true)).unwrap();
    commands.send(CallCommand::SetDeafened(true)).unwrap();

    let enter_task = tokio::spawn(async move {
        let ready = link.ready().await.unwrap().unwrap();
        let channel = link
            .directory
            .find_callable_channel(&join_args.channel)
            .unwrap();
        let entered = enter(
            &mut link,
            &tls,
            account,
            &ready,
            &me_id,
            &channel,
            &join_args,
            host(),
        )
        .await
        .unwrap();
        (link, entered)
    });

    sleep(Duration::from_millis(100)).await;
    servers.ready.open();
    let op5 = servers.op().await;
    assert_eq!(op5["op"], op::VOICE_STATE_UPDATE);
    assert_eq!(
        op5["data"]["self_mute"],
        json!(true),
        "queued SetMuted(true) before Ready must apply to initial op 5: {op5}"
    );
    assert_eq!(
        op5["data"]["self_deaf"],
        json!(true),
        "queued SetDeafened(true) before Ready must apply to initial op 5: {op5}"
    );

    let (mut link, entered) = timeout(WAIT, enter_task).await.unwrap().unwrap();
    if let Some((mut voice, _)) = entered {
        voice.shutdown(&mut link).await;
    }
    link.events.close(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn fresh_ready_during_ticket_wait_resends_join_op5_and_completes_join() {
    let events = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}/ws?v=1", events.local_addr().unwrap());
    let op5_count = Arc::new(AtomicUsize::new(0));
    let op5_count_c = Arc::clone(&op5_count);

    tokio::spawn(async move {
        // Connection 1: send Ready, receive first op 5, then drop before issuing any ticket.
        let (s1, _) = events.accept().await.unwrap();
        let mut ws1 = accept_async(MaybeTlsStream::Plain(s1)).await.unwrap();
        let _ = ws1.next().await;
        ws1.send(Message::text(
            json!({ "op": op::IDENTIFIED, "data": { "session_id": "5001", "resumed": false, "heartbeat_interval_ms": 10_000 } }).to_string(),
        ))
        .await
        .unwrap();
        ws1.send(Message::text(
            json!({
                "op": op::DISPATCH, "seq": 1, "event": "Ready",
                "data": {
                    "clients": [{ "id": ME, "name": "alice" }],
                    "voice_states": [],
                    "channels": [{ "id": LOBBY, "name": "Lobby", "type": "voice" }]
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
        while let Some(Ok(Message::Text(text))) = ws1.next().await {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["op"] == op::VOICE_STATE_UPDATE {
                op5_count_c.fetch_add(1, Ordering::SeqCst);
                break;
            }
        }
        drop(ws1);

        // Connection 2: fresh session (resumed: false) with fresh Ready; answer the re-sent op 5.
        let (s2, _) = events.accept().await.unwrap();
        let mut ws2 = accept_async(MaybeTlsStream::Plain(s2)).await.unwrap();
        let _ = ws2.next().await;
        ws2.send(Message::text(
            json!({ "op": op::IDENTIFIED, "data": { "session_id": "5002", "resumed": false, "heartbeat_interval_ms": 10_000 } }).to_string(),
        ))
        .await
        .unwrap();
        ws2.send(Message::text(
            json!({
                "op": op::DISPATCH, "seq": 1, "event": "Ready",
                "data": {
                    "clients": [{ "id": ME, "name": "alice" }],
                    "voice_states": [],
                    "channels": [{ "id": LOBBY, "name": "Lobby", "type": "voice" }]
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
        while let Some(Ok(Message::Text(text))) = ws2.next().await {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["op"] == op::VOICE_STATE_UPDATE {
                op5_count_c.fetch_add(1, Ordering::SeqCst);
                ws2.send(Message::text(
                    json!({
                        "op": op::VOICE_TICKET,
                        "nonce": v["nonce"],
                        "data": { "ticket": "t-fresh", "voice_endpoint": "ws://127.0.0.1:9" }
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                break;
            }
        }
        let _ = ws2.next().await;
    });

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
    config.ws_url = ws_url;
    config.base_delay = Duration::from_millis(20);
    config.max_delay = Duration::from_millis(40);
    let (_tx, rx) = unbounded_channel();
    let mut link = Link::new(
        EventBus::start(tls.clone(), account.clone(), config),
        None,
        Directory::new("localhost"),
        Commands::new(Some(rx)),
    );

    let ready = timeout(Duration::from_secs(3), link.ready())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let join_args = args("--tone 440");
    let channel = link
        .directory
        .find_callable_channel(&join_args.channel)
        .unwrap();
    let me_id = me();
    let res = timeout(
        Duration::from_secs(3),
        enter(
            &mut link,
            &tls,
            account,
            &ready,
            &me_id,
            &channel,
            &join_args,
            host(),
        ),
    )
    .await
    .expect("enter should re-send op 5 on fresh Ready instead of timing out");
    let (mut voice, ticket) = res.unwrap().unwrap();
    assert_eq!(ticket.ticket, "t-fresh");
    assert_eq!(op5_count.load(Ordering::SeqCst), 2);
    voice.shutdown(&mut link).await;
    link.events.close(Duration::from_millis(100)).await;
}
#[tokio::test]
async fn ring_arriving_while_waiting_for_voice_ticket_is_not_lost() {
    let events = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}/ws?v=1", events.local_addr().unwrap());
    let deadline_ms = unix_now_ms() + 60_000;

    tokio::spawn(async move {
        let (s, _) = events.accept().await.unwrap();
        let mut ws = accept_async(MaybeTlsStream::Plain(s)).await.unwrap();
        let _ = ws.next().await;
        ws.send(Message::text(
            json!({ "op": op::IDENTIFIED, "data": { "session_id": "6001", "resumed": false, "heartbeat_interval_ms": 10_000 } }).to_string(),
        ))
        .await
        .unwrap();
        ws.send(Message::text(
            json!({
                "op": op::DISPATCH, "seq": 1, "event": "Ready",
                "data": {
                    "clients": [{ "id": ME, "name": "alice" }, { "id": "200", "name": "bob" }],
                    "voice_states": [],
                    "channels": [
                        { "id": LOBBY, "name": "Lobby", "type": "voice" },
                        { "id": "600", "name": "bob", "type": "dm" }
                    ]
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["op"] == op::VOICE_STATE_UPDATE {
                // Send CallRinging while the client is still waiting for VOICE_TICKET.
                ws.send(Message::text(
                    json!({
                        "op": op::DISPATCH, "seq": 2, "event": "CallRinging",
                        "data": { "channel_id": "600", "caller_id": "200", "deadline": deadline_ms }
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                ws.send(Message::text(
                    json!({
                        "op": op::VOICE_TICKET,
                        "nonce": v["nonce"],
                        "data": { "ticket": "t-ring", "voice_endpoint": "ws://127.0.0.1:9" }
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                break;
            }
        }
        let _ = ws.next().await;
    });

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
    config.ws_url = ws_url;
    let (_tx, rx) = unbounded_channel();
    let mut link = Link::new(
        EventBus::start(tls.clone(), account.clone(), config),
        None,
        Directory::new("localhost"),
        Commands::new(Some(rx)),
    );

    let seen = Arc::new(Mutex::new(Vec::<CallEvent>::new()));
    let seen_c = Arc::clone(&seen);
    let mut h = host();
    h.events = Some(Arc::new(move |ev| seen_c.lock().unwrap().push(ev)));

    let ready = timeout(Duration::from_secs(3), link.ready())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let join_args = args("--tone 440");
    let channel = link
        .directory
        .find_callable_channel(&join_args.channel)
        .unwrap();
    let me_id = me();
    let (mut voice, _) = enter(
        &mut link, &tls, account, &ready, &me_id, &channel, &join_args, h,
    )
    .await
    .unwrap()
    .unwrap();
    let saw_ring = seen.lock().unwrap().iter().any(|ev| {
        matches!(
            ev,
            CallEvent::RingEvent(RingNotification::Incoming(r)) if r.channel_id.as_str() == "600"
        )
    });
    assert!(
        saw_ring,
        "expected CallRinging received during wait_ticket to emit RingEvent::Incoming"
    );
    voice.shutdown(&mut link).await;
    link.events.close(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn ring_arriving_during_leave_updates_directory_and_emits_rings_slice() {
    let events = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}/ws?v=1", events.local_addr().unwrap());
    let deadline_ms = unix_now_ms() + 60_000;

    tokio::spawn(async move {
        let (s, _) = events.accept().await.unwrap();
        let mut ws = accept_async(MaybeTlsStream::Plain(s)).await.unwrap();
        let _ = ws.next().await;
        ws.send(Message::text(
            json!({ "op": op::IDENTIFIED, "data": { "session_id": "7001", "resumed": false, "heartbeat_interval_ms": 10_000 } }).to_string(),
        ))
        .await
        .unwrap();
        ws.send(Message::text(
            json!({
                "op": op::DISPATCH, "seq": 1, "event": "Ready",
                "data": {
                    "clients": [{ "id": ME, "name": "alice" }, { "id": "200", "name": "bob" }],
                    "voice_states": [],
                    "channels": [
                        { "id": LOBBY, "name": "Lobby", "type": "voice" },
                        { "id": "600", "name": "bob", "type": "dm" }
                    ]
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["op"] == op::VOICE_STATE_UPDATE && v["data"]["channel_id"].is_null() {
                // Deliver CallRinging before confirming the leave.
                ws.send(Message::text(
                    json!({
                        "op": op::DISPATCH, "seq": 2, "event": "CallRinging",
                        "data": { "channel_id": "600", "caller_id": "200", "deadline": deadline_ms }
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                ws.send(Message::text(
                    json!({
                        "op": op::DISPATCH, "seq": 3, "event": "VoiceStateUpdate",
                        "data": {
                            "client_id": ME, "channel_id": null, "self_mute": false,
                            "self_deaf": false, "server_mute": false, "server_deaf": false,
                            "connected": false
                        }
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                break;
            }
        }
        let _ = ws.next().await;
    });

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
    config.ws_url = ws_url;
    let (_tx, rx) = unbounded_channel();
    let mut link = Link::new(
        EventBus::start(tls, account, config),
        None,
        Directory::new("Guild"),
        Commands::new(Some(rx)),
    );
    let rings_seen = Arc::new(Mutex::new(Vec::<pylon_call_api::Rings>::new()));
    let rings_c = Arc::clone(&rings_seen);
    link.set_rings_sink(Some(Arc::new(move |r| rings_c.lock().unwrap().push(r))));

    let _ready = timeout(Duration::from_secs(3), link.ready())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    link.current_channel = Some(Snowflake::parse(LOBBY).unwrap());
    link.declared = true;

    timeout(Duration::from_secs(3), link.leave(&me()))
        .await
        .unwrap();

    let rings = link.directory.build_rings();
    assert_eq!(rings.incoming.len(), 1);
    assert_eq!(rings.incoming[0].channel.as_str(), "600");
    assert_eq!(rings.incoming[0].caller.as_str(), "200");
    assert!(
        rings_seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.incoming.iter().any(|inc| inc.channel.as_str() == "600")),
        "expected RingsSink to receive incoming ring during leave"
    );
    link.events.close(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn one_link_enters_and_leaves_two_calls_without_recreating_event_bus() {
    let mut servers = Servers::start(Vec::new()).await;
    servers.found.open();
    let (commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let dirs_seen = Arc::new(Mutex::new(Vec::<Arc<pylon_call_api::Directory>>::new()));
    let dirs_c = Arc::clone(&dirs_seen);
    link.set_directory_sink(Some(Arc::new(move |d| dirs_c.lock().unwrap().push(d))));

    let _ready = timeout(WAIT, link.ready()).await.unwrap().unwrap().unwrap();
    assert!(!dirs_seen.lock().unwrap().is_empty());
    let channel = link.directory.find_callable_channel("Lobby").unwrap();
    let tls = net::tls_config();
    let me_id = me();

    for call_idx in 0..2 {
        let mut setup = CallSetup::from_settings(
            "localhost".into(),
            NativeSettings::default(),
            None,
            call_idx == 1,
            false,
        );
        setup.mic_device = None;
        setup.speaker_device = None;
        setup.tone = Some(Tone {
            hz: 440.0,
            pattern: crate::args::TonePattern::Steady,
        });
        setup.sides = Sides::on_the_cpu();
        setup.machine = Machine {
            audio: AudioBackend::Test,
            ask_gpu: Box::new(|_| panic!("no GPU probe expected")),
            feeds: None,
            devices_fail: false,
        };
        let _interrupt_tx = link.reset_call_interrupt();
        let call = run_call(&mut link, &tls, account.clone(), &me_id, &channel, setup);
        let drive = async {
            let op5 = servers.op().await;
            assert_eq!(op5["op"], op::VOICE_STATE_UPDATE);
            assert_eq!(op5["data"]["channel_id"], LOBBY);
            assert_eq!(op5["data"]["self_mute"], json!(call_idx == 1));
            servers.request("CreateSource").await;
            commands.send(CallCommand::Leave).unwrap();
            let leave_op5 = servers.op().await;
            assert_eq!(leave_op5["op"], op::VOICE_STATE_UPDATE);
            assert!(leave_op5["data"]["channel_id"].is_null());
        };
        let (outcome, ()) = timeout(WAIT, async { tokio::join!(call, drive) })
            .await
            .expect("call did not finish");
        outcome.unwrap();
    }

    link.events.close(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn per_call_interrupt_cancels_in_flight_connect_and_resets_for_next_call() {
    let mut servers = Servers::start(Vec::new()).await;
    servers.found.open();
    servers.dial.shut();
    let (commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let _ready = timeout(WAIT, link.ready()).await.unwrap().unwrap().unwrap();
    let channel = link.directory.find_callable_channel("Lobby").unwrap();
    let tls = net::tls_config();
    let me_id = me();

    let make_setup = || {
        let mut setup = CallSetup::from_settings(
            "localhost".into(),
            NativeSettings::default(),
            None,
            false,
            false,
        );
        setup.mic_device = None;
        setup.speaker_device = None;
        setup.sides = Sides::on_the_cpu();
        setup.machine = Machine {
            audio: AudioBackend::Test,
            ask_gpu: Box::new(|_| panic!("no GPU probe expected")),
            feeds: None,
            devices_fail: false,
        };
        setup
    };

    // First call is cancelled via its per-call interrupt while waiting to dial the voice node.
    let cancel_first = link.reset_call_interrupt();
    let first = run_call(
        &mut link,
        &tls,
        account.clone(),
        &me_id,
        &channel,
        make_setup(),
    );
    let interrupt_task = async {
        servers.request("dialed").await;
        cancel_first.send(true).unwrap();
    };
    let (outcome, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(first, interrupt_task)
    })
    .await
    .expect("per-call interrupt must cancel blocked connect");
    outcome.unwrap();
    // Drain the first join's op 5 and leave op 5.
    while servers.ops.try_recv().is_ok() {}

    // Resetting the per-call interrupt lets a second call on the same Link succeed.
    servers.dial.open();
    let _cancel_second = link.reset_call_interrupt();
    let second = run_call(&mut link, &tls, account, &me_id, &channel, make_setup());
    let finish_second = async {
        servers.request("SetCapabilities").await;
        commands.send(CallCommand::Leave).unwrap();
    };
    let (outcome, ()) = timeout(WAIT, async { tokio::join!(second, finish_second) })
        .await
        .expect("second call after interrupt reset did not finish");
    outcome.unwrap();
    link.events.close(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn non_mute_commands_queued_during_join_apply_on_first_call_turn() {
    let mut servers = Servers::start(Vec::new()).await;
    servers.ready.shut();
    let (commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let join_args = args("--tone 440");
    let tls = net::tls_config();
    let me_id = me();

    commands.send(CallCommand::SetMasterVolume(0.42)).unwrap();
    commands.send(CallCommand::SetMuted(true)).unwrap();

    let enter_task = tokio::spawn(async move {
        let ready = link.ready().await.unwrap().unwrap();
        let channel = link
            .directory
            .find_callable_channel(&join_args.channel)
            .unwrap();
        let entered = enter(
            &mut link,
            &tls,
            account,
            &ready,
            &me_id,
            &channel,
            &join_args,
            host(),
        )
        .await
        .unwrap();
        (link, entered)
    });

    sleep(Duration::from_millis(100)).await;
    servers.ready.open();
    let op5 = servers.op().await;
    assert_eq!(op5["data"]["self_mute"], json!(true));

    let (mut link, entered) = timeout(WAIT, enter_task).await.unwrap().unwrap();
    let (mut voice, _ticket) = entered.unwrap();
    // SetMasterVolume(0.42) stayed queued in link.commands for the first turn of VoiceSession::run.
    commands.send(CallCommand::Leave).unwrap();
    timeout(WAIT, voice.run(&mut link, None))
        .await
        .unwrap()
        .unwrap();
    assert!((voice.master_volume - 0.42).abs() < 1e-4);
    voice.shutdown(&mut link).await;
    link.events.close(Duration::from_millis(100)).await;
}

#[cfg(target_os = "linux")]
fn process_sigcgt_mask() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with("SigCgt:"))
        .expect("SigCgt line in /proc/self/status");
    let hex = line.trim_start_matches("SigCgt:").trim();
    u64::from_str_radix(hex, 16).unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn library_join_does_not_install_process_sigint_handler() {
    const SIGINT_BIT: u64 = 1 << 1;
    let before = process_sigcgt_mask();
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = silent.local_addr().unwrap().to_string();
    let Ok(crate::args::Command::Join(join_args)) = crate::args::parse(
        ["join", "--host", &host, "--user", "u", "--channel", "c"].map(String::from),
    ) else {
        panic!("join arguments did not parse");
    };
    let (cmd_tx, cmd_rx) = unbounded_channel();
    cmd_tx.send(CallCommand::Leave).unwrap();
    let hooks = CallHooks {
        commands: Some(cmd_rx),
        quiet_stdout: true,
        ..CallHooks::default()
    };
    timeout(
        WAIT,
        join_with_credential(join_args, AuthCredential::Password("p".into()), hooks),
    )
    .await
    .unwrap()
    .unwrap();
    // Give any spawned signal task a chance to register SIGINT.
    sleep(Duration::from_millis(50)).await;
    let after = process_sigcgt_mask();
    assert_eq!(
        after & SIGINT_BIT,
        before & SIGINT_BIT,
        "library join must not register a process-wide SIGINT handler (before={before:#x}, after={after:#x})"
    );
}

#[tokio::test]
async fn shutdown_leave_sends_op5_before_closing_transports_and_voice_socket() {
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let mut servers = Servers::start(Vec::new()).await;
    servers.found.open();
    let (_commands, received) = unbounded_channel();
    let (mut link, account) = servers.link(received);
    let _ready = timeout(WAIT, link.ready()).await.unwrap().unwrap().unwrap();
    let channel = link.directory.find_callable_channel("Lobby").unwrap();
    let tls = net::tls_config();
    let me_id = me();

    let mut setup = CallSetup::from_settings(
        "localhost".into(),
        NativeSettings::default(),
        None,
        false,
        false,
    );
    setup.mic_device = None;
    setup.speaker_device = None;
    setup.tone = Some(Tone {
        hz: 440.0,
        pattern: crate::args::TonePattern::Steady,
    });
    setup.sides = Sides::on_the_cpu();
    setup.machine = Machine {
        audio: AudioBackend::Test,
        ask_gpu: Box::new(|_| panic!("no GPU probe expected")),
        feeds: None,
        devices_fail: false,
    };

    let interrupt_tx = link.reset_call_interrupt();
    let call = run_call(&mut link, &tls, account, &me_id, &channel, setup);
    let order_drive = Arc::clone(&order);
    let drive = async move {
        let join_op5 = servers.op().await;
        assert_eq!(join_op5["op"], op::VOICE_STATE_UPDATE);
        servers.request("CreateSource").await;
        interrupt_tx.send(true).unwrap();

        let mut saw_leave = false;
        let mut saw_close = false;
        let deadline = tokio::time::Instant::now() + WAIT;
        while !(saw_leave && saw_close) {
            tokio::select! {
                Some(frame) = servers.ops.recv() => {
                    if frame["op"] == op::VOICE_STATE_UPDATE && frame["data"]["channel_id"].is_null() {
                        order_drive.lock().unwrap().push("op5_leave");
                        saw_leave = true;
                    }
                }
                Some(asked) = servers.asked.recv() => {
                    if asked.get("CloseTransport").is_some() {
                        order_drive.lock().unwrap().push("close_transport");
                        saw_close = true;
                    }
                }
                () = tokio::time::sleep_until(deadline) => break,
            }
        }
    };
    let (outcome, ()) = timeout(WAIT, async { tokio::join!(call, drive) })
        .await
        .expect("call did not shut down in time");
    outcome.unwrap();

    let recorded = order.lock().unwrap().clone();
    assert_eq!(
        recorded.first().copied(),
        Some("op5_leave"),
        "shutdown must send op 5 leave before closing voice transports: {recorded:?}"
    );
    link.events.close(Duration::from_millis(100)).await;
}

/// A call without a microphone on the made-up devices.
fn plain_setup() -> CallSetup {
    let mut setup = CallSetup::from_settings(
        "localhost".into(),
        NativeSettings::default(),
        None,
        false,
        false,
    );
    setup.mic_device = None;
    setup.speaker_device = None;
    setup.sides = Sides::on_the_cpu();
    setup.machine = Machine::for_backend(AudioBackend::Test);
    setup
}

#[tokio::test]
async fn a_call_that_ends_before_it_is_joined_has_given_the_programs_tap_back() {
    let too_large = Snowflake::parse("99999999999999999999").unwrap();
    for (why, id, left, devices_fail, said) in [
        ("left before its devices are opened", me(), true, false, ""),
        (
            "its devices cannot be opened",
            me(),
            false,
            true,
            "no thread",
        ),
        (
            "its own id is no number it can use",
            too_large,
            false,
            false,
            "is no u64",
        ),
    ] {
        let servers = Servers::start(Vec::new()).await;
        servers.found.open();
        let (commands, received) = unbounded_channel();
        let (mut link, account) = servers.link(received);
        let _ready = timeout(WAIT, link.ready()).await.unwrap().unwrap().unwrap();
        let channel = link.directory.find_callable_channel("Lobby").unwrap();
        let tls = net::tls_config();
        let (feed, tap) = pylon_voice_audio::program();
        feed.set_running(true);
        let home = Arc::new(Mutex::new(None));
        let mut setup = plain_setup();
        setup.program = Some(tap);
        setup.program_home = Some(Arc::clone(&home));
        setup.machine.devices_fail = devices_fail;
        if left {
            commands.send(CallCommand::Leave).unwrap();
        }
        let _interrupt = link.reset_call_interrupt();
        let entering = enter_call(&mut link, &tls, account, &id, &channel, setup);
        match timeout(WAIT, entering).await.expect(why) {
            Ok(entered) => assert!(left && entered.is_none(), "{why}"),
            Err(end) => assert!(format!("{end:?}").contains(said), "{why}: {end:?}"),
        }
        let given_back = home.lock().unwrap().take();
        assert!(given_back.is_some_and(|tap| tap.is_running()), "{why}");
        link.events.close(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn devices_let_go_of_while_the_output_still_opens_give_the_programs_tap_back() {
    for stopped in [true, false] {
        let slow = crate::settings::AudioSettings {
            output_device: pylon_voice_audio::TEST_SLOW_OUTPUT.into(),
            ..Default::default()
        };
        let config = AudioConfig {
            output: slow.output_device_parsed(),
            ..AudioConfig::default()
        };
        let (audio, _feeder, _told) =
            VoiceAudio::open_in_background(config, AudioBackend::Test).unwrap();
        let (feed, tap) = pylon_voice_audio::program();
        feed.set_running(true);
        audio.set_program(tap);
        audio.open_output();
        let home = Arc::new(Mutex::new(None));
        let mut devices = Devices::new(audio, Some(Arc::clone(&home)));
        sleep(Duration::from_millis(100)).await;
        assert!(devices.opening());
        if stopped {
            devices.stop_off_task(None).await;
            assert!(home.lock().unwrap().is_some());
        }
        drop(devices);
        let until = tokio::time::Instant::now() + WAIT;
        while home.lock().unwrap().is_none() && tokio::time::Instant::now() < until {
            sleep(Duration::from_millis(5)).await;
        }
        let tap = home.lock().unwrap().take();
        assert!(tap.is_some_and(|tap| tap.is_running()));
    }
}

mod reconnect_and_switch_tests {
    use super::*;

    const FULL: &str = "999";
    const OTHER: &str = "500";
    const DM_TARGET: &str = "600";

    #[derive(Default, Debug, Clone)]
    struct Known {
        channel: Option<String>,
        self_mute: bool,
        self_deaf: bool,
    }

    struct StrictBackend {
        servers: Servers,
        up: Gate,
        resumes: Gate,
        keep_voice_on_fresh_ready: Gate,
        known: Arc<Mutex<Known>>,
        push: Arc<Mutex<Option<UnboundedSender<Message>>>>,
    }

    fn voice_state_frame(known: &Known) -> Value {
        json!({ "op": op::DISPATCH, "seq": 7, "event": "VoiceStateUpdate", "data": {
            "client_id": ME,
            "channel_id": known.channel,
            "self_mute": known.self_mute,
            "self_deaf": known.self_deaf,
            "server_mute": false,
            "server_deaf": false,
            "connected": known.channel.is_some(),
        }})
    }

    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    async fn strict_backend_socket(
        ws: Ws,
        ops: UnboundedSender<Value>,
        push_slot: Arc<Mutex<Option<UnboundedSender<Message>>>>,
        endpoint: String,
        resumed: bool,
        known: Arc<Mutex<Known>>,
    ) {
        let (mut out, mut into) = ws.split();
        let (tx, mut rx) = unbounded_channel::<Message>();
        *push_slot.lock().unwrap() = Some(tx.clone());
        let _writer = AbortOnDrop(tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if out.send(msg).await.is_err() {
                    return;
                }
            }
        }));
        while let Some(Ok(Message::Text(text))) = into.next().await {
            let frame: Value = serde_json::from_str(&text).unwrap();
            let what = frame["op"].as_u64().unwrap() as u32;
            let mut answers = Vec::new();
            match what {
                op::HEARTBEAT => answers.push(json!({ "op": op::HEARTBEAT_ACK })),
                op::IDENTIFY => {
                    answers.push(json!({ "op": op::IDENTIFIED, "data": {
                        "session_id": "3001", "resumed": resumed, "heartbeat_interval_ms": 10_000,
                    }}));
                    if !resumed {
                        let voice_states = {
                            let k = known.lock().unwrap();
                            if k.channel.is_some() {
                                vec![json!({
                                    "client_id": ME,
                                    "channel_id": k.channel,
                                    "self_mute": k.self_mute,
                                    "self_deaf": k.self_deaf,
                                    "server_mute": false,
                                    "server_deaf": false,
                                    "connected": true,
                                })]
                            } else {
                                Vec::new()
                            }
                        };
                        answers.push(json!({ "op": op::DISPATCH, "seq": 1, "event": "Ready", "data": {
                            "clients": [{ "id": ME, "name": "alice" }, { "id": "200", "name": "bob" }],
                            "voice_states": voice_states,
                            "channels": [
                                { "id": LOBBY, "name": "Lobby", "type": "voice" },
                                { "id": OTHER, "name": "Other", "type": "voice" },
                                { "id": FULL, "name": "Full", "type": "voice" },
                                { "id": DM_TARGET, "name": "DM Bob", "type": "dm", "participant_ids": [ME, "200"] }
                            ],
                        }}));
                    }
                }
                _ => {
                    let _ = ops.send(frame.clone());
                    let mut k = known.lock().unwrap();
                    let refuse = |code: &str| {
                        json!({ "op": op::ERROR, "nonce": frame["nonce"], "data": {
                            "op": what, "code": code, "message": code,
                        }})
                    };
                    let ticket = json!({ "op": op::VOICE_TICKET, "nonce": frame["nonce"], "data": {
                        "ticket": "t", "voice_endpoint": endpoint,
                    }});
                    match what {
                        op::VOICE_STATE_UPDATE if frame["data"]["channel_id"] == FULL => {
                            answers.push(refuse("channel_full"));
                        }
                        op::VOICE_STATE_UPDATE => {
                            let was = k.channel.clone();
                            if let Some(to) = frame["data"].get("channel_id") {
                                k.channel = to.as_str().map(String::from);
                            }
                            k.self_mute =
                                frame["data"]["self_mute"].as_bool().unwrap_or(k.self_mute);
                            k.self_deaf =
                                frame["data"]["self_deaf"].as_bool().unwrap_or(k.self_deaf);
                            answers.push(voice_state_frame(&k));
                            if was.is_none() && k.channel.is_some() {
                                answers.push(ticket);
                            }
                        }
                        op::REQUEST_VOICE_TICKET => answers.push(match k.channel {
                            Some(_) => ticket,
                            None => refuse("not_in_voice"),
                        }),
                        op::WATCH_STREAM => answers.push(json!({
                            "op": op::STREAM_WATCHING, "nonce": frame["nonce"],
                            "data": { "stream_key": frame["data"]["stream_key"] },
                        })),
                        _ => {}
                    }
                }
            }
            for answer in answers {
                if tx.send(Message::text(answer.to_string())).is_err() {
                    return;
                }
            }
        }
    }

    impl StrictBackend {
        async fn start(sources: Vec<Value>) -> Self {
            let mut servers = Servers::start(sources).await;
            servers.found.open();
            let (ops_tx, ops) = unbounded_channel();
            let events = TcpListener::bind("127.0.0.1:0").await.unwrap();
            servers.ws_url = format!("ws://{}/ws?v=1", events.local_addr().unwrap());
            servers.ops = ops;
            let node = servers.node_url.clone();
            let (up, resumes, keep_voice_on_fresh_ready) =
                (Gate::new(true), Gate::new(true), Gate::new(false));
            let known = Arc::new(Mutex::new(Known::default()));
            let push = Arc::new(Mutex::new(None));
            tokio::spawn({
                let (up, resumes, keep_voice) = (
                    up.clone(),
                    resumes.clone(),
                    keep_voice_on_fresh_ready.clone(),
                );
                let (known, push) = (Arc::clone(&known), Arc::clone(&push));
                async move {
                    let mut first = true;
                    while let Ok((stream, _)) = events.accept().await {
                        if !*up.0.borrow() {
                            continue;
                        }
                        let resumed = !std::mem::take(&mut first) && *resumes.0.borrow();
                        if !resumed && !*keep_voice.0.borrow() {
                            *known.lock().unwrap() = Known::default();
                        }
                        let ws = accept_async(MaybeTlsStream::Plain(stream)).await.unwrap();
                        let session = strict_backend_socket(
                            ws,
                            ops_tx.clone(),
                            Arc::clone(&push),
                            node.clone(),
                            resumed,
                            Arc::clone(&known),
                        );
                        let mut down = up.0.subscribe();
                        tokio::spawn(async move {
                            tokio::select! {
                                () = session => {}
                                _ = down.wait_for(|up| !*up) => {}
                            }
                        });
                    }
                }
            });
            Self {
                servers,
                up,
                resumes,
                keep_voice_on_fresh_ready,
                known,
                push,
            }
        }

        fn known(&self) -> Known {
            self.known.lock().unwrap().clone()
        }

        fn push_event(&self, frame: Value) {
            let tx = self.push.lock().unwrap().clone().expect("backend ws");
            tx.send(Message::text(frame.to_string())).unwrap();
        }
    }

    fn collect_events() -> (CallEventSink, Arc<Mutex<Vec<CallEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&events);
        (
            Arc::new(move |event| kept.lock().unwrap().push(event)),
            events,
        )
    }

    async fn wait_until(what: &str, mut holds: impl FnMut() -> bool) {
        for _ in 0..1000 {
            if holds() {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    fn events_connected(events: &Arc<Mutex<Vec<CallEvent>>>) -> Option<bool> {
        let events = events.lock().unwrap();
        events.iter().rev().find_map(|event| match event {
            CallEvent::EventsState { connected, .. } => Some(*connected),
            _ => None,
        })
    }

    fn bob_microphone() -> Value {
        json!({ "node": "a:1", "owner": "200", "kind": { "type": "Microphone" } })
    }

    #[tokio::test]
    async fn call_recovers_when_voice_node_and_event_session_are_both_lost() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (sink, events) = collect_events();
        let (_commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        let (mut voice, ticket) = entered(&mut link, account, &args("--tone 440"), h).await;
        voice.recovery.recovered();
        let scenario = async {
            backend.servers.request("CreateSink").await;
            backend.resumes.shut();
            backend.up.shut();
            wait_until("event socket lost", || {
                events_connected(&events) == Some(false)
            })
            .await;
            backend.servers.close_session(4003);
            sleep(Duration::from_millis(1500)).await;
            backend.up.open();
            backend.servers.request("CreateSink").await;
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended instead of recovering: {ended:?}"),
            () = scenario => {}
        }
    }

    #[tokio::test]
    async fn unmute_during_event_socket_drop_reaches_backend_after_resume() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (sink, events) = collect_events();
        let (commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        h.start_muted = true;
        let (mut voice, ticket) = entered(&mut link, account, &args("--tone 440"), h).await;
        let scenario = async {
            backend.servers.request("CreateSink").await;
            assert!(backend.known().self_mute);
            backend.up.shut();
            wait_until("event socket lost", || {
                events_connected(&events) == Some(false)
            })
            .await;
            commands.send(CallCommand::SetMuted(false)).unwrap();
            sleep(Duration::from_millis(100)).await;
            backend.up.open();
            wait_until("event socket back", || {
                events_connected(&events) == Some(true)
            })
            .await;
            sleep(Duration::from_secs(2)).await;
            let known = backend.known();
            assert_eq!(known.channel.as_deref(), Some(LOBBY));
            assert!(
                !known.self_mute,
                "backend still has us muted after event socket resumed: {known:?}"
            );
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended unexpectedly: {ended:?}"),
            () = scenario => {}
        }
    }

    #[tokio::test]
    async fn fresh_ready_listing_us_in_voice_restates_mute_and_deafen_flags() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        backend.resumes.shut();
        backend.keep_voice_on_fresh_ready.open();
        let (sink, events) = collect_events();
        let (commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        let (mut voice, ticket) = entered(&mut link, account, &args("--tone 440"), h).await;
        let scenario = async {
            backend.servers.request("CreateSink").await;
            assert!(!backend.known().self_deaf);
            backend.up.shut();
            wait_until("event socket lost", || {
                events_connected(&events) == Some(false)
            })
            .await;
            commands.send(CallCommand::SetDeafened(true)).unwrap();
            sleep(Duration::from_millis(100)).await;
            backend.up.open();
            wait_until("event socket back", || {
                events_connected(&events) == Some(true)
            })
            .await;
            sleep(Duration::from_secs(2)).await;
            let known = backend.known();
            assert_eq!(known.channel.as_deref(), Some(LOBBY));
            assert!(
                known.self_deaf,
                "fresh Ready listing us in voice must restate deafen flag: {known:?}"
            );
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended unexpectedly: {ended:?}"),
            () = scenario => {}
        }
    }

    #[tokio::test]
    async fn muting_immediately_after_channel_switch_does_not_revert_switch() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let (mut voice, ticket) = entered(&mut link, account, &args("--tone 440"), host()).await;
        let scenario = async {
            backend.servers.request("CreateSink").await;
            commands
                .send(CallCommand::SwitchChannel(Snowflake::parse(OTHER).unwrap()))
                .unwrap();
            commands.send(CallCommand::SetMuted(true)).unwrap();
            sleep(Duration::from_millis(800)).await;
            let known = backend.known();
            assert!(known.self_mute);
            assert_eq!(
                known.channel.as_deref(),
                Some(OTHER),
                "op 5 mute after switch must not revert channel to {LOBBY}: {known:?}"
            );
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended unexpectedly: {ended:?}"),
            () = scenario => {}
        }
    }

    #[tokio::test]
    async fn stream_watch_requested_while_event_socket_is_down_is_asked_after_reconnect() {
        let stream = json!({ "node": "a:3", "owner": "200",
            "kind": { "type": "Stream", "attr": { "codec": "H264High", "stream_key": SHARE } } });
        let mut backend = StrictBackend::start(vec![bob_microphone(), stream]).await;
        let (sink, events) = collect_events();
        let (commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        let (mut voice, ticket) = entered(&mut link, account, &args(""), h).await;
        let key: StreamKey = serde_json::from_value(json!(SHARE)).unwrap();
        let scenario = async {
            backend.servers.request("CreateSink").await;
            while backend.servers.ops.try_recv().is_ok() {}
            backend.up.shut();
            wait_until("event socket lost", || {
                events_connected(&events) == Some(false)
            })
            .await;
            commands
                .send(CallCommand::WatchStream(key.clone()))
                .unwrap();
            sleep(Duration::from_millis(100)).await;
            backend.up.open();
            wait_until("event socket back", || {
                events_connected(&events) == Some(true)
            })
            .await;
            let asked = timeout(Duration::from_secs(2), async {
                loop {
                    if backend.servers.ops.recv().await.unwrap()["op"] == op::WATCH_STREAM {
                        return;
                    }
                }
            });
            assert!(
                asked.await.is_ok(),
                "unanswered op 9 watch grant was never re-asked after event socket returned"
            );
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended unexpectedly: {ended:?}"),
            () = scenario => {}
        }
    }

    #[tokio::test]
    async fn new_video_tile_announces_member_current_name_after_rename() {
        let mut servers = Servers::start(vec![webcam()]).await;
        servers.found.open();
        let (sink, events) = collect_events();
        let (_commands, received) = unbounded_channel();
        let (mut link, account) = servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        h.video_device = Some(VideoDevice::SoftwareOnly);
        h.video_output = Some(media_tests::Host::default().builder());
        let (mut voice, ticket) = entered(&mut link, account, &args("--watch webcam"), h).await;
        let renamed = json!({ "op": op::DISPATCH, "seq": 9, "event": "ClientModified", "data": {
            "id": "200", "name": "robert",
        }});
        let renamed = EventFrame::parse(&renamed.to_string()).unwrap();
        voice.on_event(&mut link, &renamed).await.unwrap();
        let shown = async {
            servers.request("CreateSink").await;
            let name = || {
                let events = events.lock().unwrap();
                events.iter().find_map(|event| match event {
                    CallEvent::VideoSinkAdded { member_name, .. } => Some(member_name.clone()),
                    _ => None,
                })
            };
            wait_until("video sink added", || name().is_some()).await;
            name().unwrap()
        };
        let name = tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended unexpectedly: {ended:?}"),
            name = shown => name,
        };
        assert_eq!(name, "robert");
    }

    #[tokio::test]
    async fn refused_channel_switch_keeps_existing_channel_audio_sinks_and_emits_join_failed() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (sink, events) = collect_events();
        let (commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        let (mut voice, ticket) = entered(&mut link, account, &args(""), h).await;
        let scenario = async {
            backend.servers.request("ConfigureSink").await;
            sleep(Duration::from_millis(200)).await;
            commands
                .send(CallCommand::SwitchChannel(Snowflake::parse(FULL).unwrap()))
                .unwrap();
            sleep(Duration::from_millis(1000)).await;
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended unexpectedly: {ended:?}"),
            () = scenario => {}
        }
        assert_eq!(voice.channel.as_str(), LOBBY);
        assert_eq!(
            voice.media.receiving(),
            1,
            "refused switch must not drop existing channel microphone sinks"
        );
        let saw_join_failed = events.lock().unwrap().iter().any(|ev| {
            matches!(
                ev,
                CallEvent::Notice(crate::Notice::JoinFailed { channel, .. })
                    if channel.as_str() == FULL
            )
        });
        assert!(
            saw_join_failed,
            "refused switch must emit Notice::JoinFailed"
        );
    }

    #[tokio::test]
    async fn unsent_channel_switch_while_event_bus_is_down_keeps_healthy_voice_session() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (sink, events) = collect_events();
        let (commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        let (mut voice, ticket) = entered(&mut link, account, &args(""), h).await;
        let scenario = async {
            backend.servers.request("ConfigureSink").await;
            backend.up.shut();
            wait_until("event socket lost", || {
                events_connected(&events) == Some(false)
            })
            .await;
            commands
                .send(CallCommand::SwitchChannel(Snowflake::parse(OTHER).unwrap()))
                .unwrap();
            sleep(Duration::from_millis(500)).await;
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("call ended unexpectedly: {ended:?}"),
            () = scenario => {}
        }
        assert!(
            voice.outage.is_none(),
            "unsent switch while event bus is down must not tear down a healthy voice session"
        );
        assert_eq!(voice.media.receiving(), 1);
    }

    #[tokio::test]
    async fn moderator_move_crossing_dm_switch_ignores_dm_null_and_lands_in_dm() {
        let backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (sink, events) = collect_events();
        let (commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let mut h = host();
        h.events = Some(sink);
        let (mut voice, ticket) = entered(&mut link, account, &args(""), h).await;
        let session_log = Arc::new(Mutex::new(Vec::<SessionEvent>::new()));
        let sess_c = Arc::clone(&session_log);
        voice.session_events = Some(Arc::new(move |ev| sess_c.lock().unwrap().push(ev)));
        // Inject the op 5 switch into DM without the strict backend answering yet, then deliver
        // a moderator move to OTHER, followed by the DM's first-half null and second-half DM.
        let dm = Snowflake::parse(DM_TARGET).unwrap();
        let other = Snowflake::parse(OTHER).unwrap();
        voice
            .on_switch_channel(&mut link, dm.clone())
            .await
            .unwrap();
        let mod_move = EventFrame::parse(
            &json!({ "op": op::DISPATCH, "seq": 10, "event": "VoiceStateUpdate", "data": {
                "client_id": ME, "channel_id": OTHER, "self_mute": false, "self_deaf": false,
                "server_mute": false, "server_deaf": false, "connected": true,
            }})
            .to_string(),
        )
        .unwrap();
        voice.on_event(&mut link, &mod_move).await.unwrap();
        assert_eq!(voice.channel, other);

        let dm_first_half_null = EventFrame::parse(
            &json!({ "op": op::DISPATCH, "seq": 11, "event": "VoiceStateUpdate", "data": {
                "client_id": ME, "channel_id": null, "self_mute": false, "self_deaf": false,
                "server_mute": false, "server_deaf": false, "connected": true,
            }})
            .to_string(),
        )
        .unwrap();
        voice.on_event(&mut link, &dm_first_half_null).await.expect(
            "first-half null of pending DM switch after moderator move must not end the call",
        );

        let dm_second_half = EventFrame::parse(
            &json!({ "op": op::DISPATCH, "seq": 12, "event": "VoiceStateUpdate", "data": {
                "client_id": ME, "channel_id": DM_TARGET, "self_mute": false, "self_deaf": false,
                "server_mute": false, "server_deaf": false, "connected": true,
            }})
            .to_string(),
        )
        .unwrap();
        voice.on_event(&mut link, &dm_second_half).await.unwrap();
        assert_eq!(voice.channel, dm);
        let log = session_log.lock().unwrap().clone();
        assert!(
            log.iter().any(|ev| matches!(
                ev,
                SessionEvent::ChannelChanged {
                    to: Some(to),
                    by: ChangedBy::Moderator,
                    ..
                } if *to == other
            )),
            "expected Moderator move to {other}, got {log:?}"
        );
        assert!(
            log.iter().any(|ev| matches!(
                ev,
                SessionEvent::ChannelChanged {
                    from: Some(from),
                    to: Some(to),
                    by: ChangedBy::Us,
                } if *from == other && *to == dm
            )),
            "expected Us move from {other} to {dm}, got {log:?}"
        );
        assert!(
            matches!(log.last(), Some(SessionEvent::Phase(CallPhase::Connected { channel })) if *channel == dm),
            "expected final Connected phase on {dm}, got {log:?}"
        );
        let _ = (commands, events, ticket);
        voice.shutdown(&mut link).await;
        link.events.close(Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn null_voice_state_waits_for_voice_close_code_before_ending_as_taken_out() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (_commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let (mut voice, ticket) = entered(&mut link, account, &args(""), host()).await;
        let driver = async {
            backend.servers.request("CreateSink").await;
            // Send channel_id: null from the backend, then wait 300 ms and send 4006 Kicked on
            // the voice socket. The call must wait rather than ending immediately on null.
            backend.push_event(json!({
                "op": op::DISPATCH,
                "seq": 20,
                "event": "VoiceStateUpdate",
                "data": {
                    "client_id": ME,
                    "channel_id": null,
                    "self_mute": false,
                    "self_deaf": false,
                    "server_mute": false,
                    "server_deaf": false,
                    "connected": false,
                }
            }));
            sleep(Duration::from_millis(300)).await;
            backend.servers.close_session(4006);
            std::future::pending::<()>().await
        };
        let ended = tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => ended,
            () = driver => unreachable!(),
        };
        let err = ended.expect_err("kicked call must end with error");
        assert_eq!(
            err,
            CallEnd::Kicked,
            "expected close code 4006 (kicked) to classify end instead of immediate taken-out, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn null_voice_state_during_active_outage_waits_for_recovery() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (_commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let (mut voice, ticket) = entered(&mut link, account, &args(""), host()).await;
        voice.recovery.recovered();
        let scenario = async {
            backend.servers.request("CreateSink").await;
            // Trigger an outage on the voice socket (4003 forces fresh ticket recovery).
            backend.servers.close_session(4003);
            sleep(Duration::from_millis(100)).await;
            // Backend briefly sends channel_id: null during the outage, then restores us to LOBBY.
            backend.push_event(json!({
                "op": op::DISPATCH,
                "seq": 21,
                "event": "VoiceStateUpdate",
                "data": {
                    "client_id": ME,
                    "channel_id": null,
                    "self_mute": false,
                    "self_deaf": false,
                    "server_mute": false,
                    "server_deaf": false,
                    "connected": false,
                }
            }));
            sleep(Duration::from_millis(100)).await;
            backend.push_event(json!({
                "op": op::DISPATCH,
                "seq": 22,
                "event": "VoiceStateUpdate",
                "data": {
                    "client_id": ME,
                    "channel_id": LOBBY,
                    "self_mute": false,
                    "self_deaf": false,
                    "server_mute": false,
                    "server_deaf": false,
                    "connected": true,
                }
            }));
            // Recovery completes and creates the microphone sink again without ending the call.
            backend.servers.request("CreateSink").await;
        };
        tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => panic!("null during outage prematurely ended call: {ended:?}"),
            () = scenario => {}
        }
    }

    #[tokio::test]
    async fn null_voice_state_without_close_code_ends_as_taken_out_after_wait() {
        let mut backend = StrictBackend::start(vec![bob_microphone()]).await;
        let (_commands, received) = unbounded_channel();
        let (mut link, account) = backend.servers.link(received);
        let (mut voice, ticket) = entered(&mut link, account, &args(""), host()).await;
        let sent_at = Arc::new(Mutex::new(None::<StdInstant>));
        let sent_at_c = Arc::clone(&sent_at);
        let driver = async {
            backend.servers.request("CreateSink").await;
            *sent_at_c.lock().unwrap() = Some(StdInstant::now());
            backend.push_event(json!({
                "op": op::DISPATCH,
                "seq": 25,
                "event": "VoiceStateUpdate",
                "data": {
                    "client_id": ME,
                    "channel_id": null,
                    "self_mute": false,
                    "self_deaf": false,
                    "server_mute": false,
                    "server_deaf": false,
                    "connected": false,
                }
            }));
            std::future::pending::<()>().await
        };
        let ended = tokio::select! {
            ended = voice.hold(&mut link, ticket, None) => ended,
            () = driver => unreachable!(),
        };
        let elapsed = sent_at.lock().unwrap().unwrap().elapsed();
        assert_eq!(ended, Err(CallEnd::TakenOut));
        assert!(
            elapsed >= Duration::from_millis(2_500),
            "null voice state ended too quickly without waiting for a close code: {elapsed:?}"
        );
    }
}
