// The voice process end to end: the sidecar's own binary, started with `--test-hooks` so that its
// devices are made up (a tone, silence, an output that throws its sound away) and nothing of the
// machine's audio is opened, driven over its JSON lines against a stand-in for the node on
// loopback: str0m, ICE-lite and the DTLS server, one per transport, as the node runs them. The
// stand-in records what the sidecar's microphone sends, and relays the microphone of a peer (a
// `pylon_media::MicSession` in this process sending a tone) to the sidecar's receive transport,
// as the node's consumer of it would. Only in a build with the `voice` feature.

#![cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::UdpSocket,
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pylon_e2ee::{Codec, Decryptor, Format, Source};
use pylon_media::{E2eeParams, MicOpus, MicParams, MicSession, SourceBinding, audio::ToneAudioSource};
use serde_json::{Map, Value, json};
use str0m::{
    Candidate, Event as RtcEvent, Input, Output, Rtc,
    config::Fingerprint,
    format::{Codec as RtpCodec, FormatParams},
    ice::IceCreds,
    media::{Frequency, MediaKind},
    net::{Protocol, Receive},
    rtp::{Extension, ExtensionMap, ExtensionValues, RtpPacket, RtpWrite, Ssrc},
};

const OUR_KEY: [u8; 16] = [0x5a; 16];
const NEXT_KEY: [u8; 16] = [0x3c; 16];
const PEER_KEY: [u8; 16] = [0x71; 16];
const OUR_KID: u8 = 2;
const OUR_COUNTER: u32 = 811_234;
/// The peer's client id.
const PEER: u64 = 1_204_998_712_233_918_464;
const PEER_EPOCH: u8 = 3;
/// Another client, with no microphone here.
const OTHER: u64 = 1_204_998_712_233_918_465;
/// The peer's microphone as the node's consumer of it on the sidecar's receive transport.
const CONSUMER: (&str, u32) = ("3", 3_000_000_001);
/// The test data router's Opus payload type.
const PT: u8 = 100;

fn caps() -> Value {
    serde_json::from_str(include_str!("../../pylon-media/testdata/router_rtp_capabilities_opus.json")).unwrap()
}

fn consumer(mid: &str, ssrc: u32) -> Value {
    let mut consumer: Value = serde_json::from_str(include_str!("../../pylon-media/testdata/consumer_opus.json")).unwrap();
    consumer["mid"] = json!(mid);
    consumer["encodings"][0]["ssrc"] = json!(ssrc);
    consumer
}

fn b64(key: &[u8]) -> String {
    STANDARD.encode(key)
}

/// `{name: body}`.
fn request(name: &str, body: Value) -> Value {
    let mut object = Map::new();
    object.insert(name.into(), body);
    Value::Object(object)
}

fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

// ─── The sidecar ─────────────────────────────────────────────────

/// The sidecar's binary, its lines as they come and everything it wrote.
struct Sidecar {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    /// Everything on stdout and stderr, as written.
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
    /// The threads reading stdout and stderr, until joined.
    readers: Vec<JoinHandle<()>>,
    /// Every message read so far, in order.
    seen: Vec<Value>,
}

impl Sidecar {
    fn start(args: &[&str], log: &str) -> Sidecar {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pylon-media-host"))
            .args(args)
            .env("PYLON_MEDIA_LOG", log)
            // The protocol's tests touch no GPU.
            .env("PYLON_MEDIA_TEST_GPU", "none")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (lines_tx, lines) = mpsc::channel();
        let stdout = Arc::new(Mutex::new(String::new()));
        let stderr = Arc::new(Mutex::new(String::new()));
        let mut readers = Vec::new();
        {
            let out = child.stdout.take().unwrap();
            let all = stdout.clone();
            readers.push(std::thread::spawn(move || {
                for line in BufReader::new(out).lines() {
                    let Ok(line) = line else { return };
                    {
                        let mut all = all.lock().unwrap();
                        all.push_str(&line);
                        all.push('\n');
                    }
                    let value: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON on stdout: {line}"));
                    let _ = lines_tx.send(value);
                }
            }));
        }
        {
            let mut err = child.stderr.take().unwrap();
            let all = stderr.clone();
            readers.push(std::thread::spawn(move || {
                let mut buffer = [0u8; 65536];
                while let Ok(n) = err.read(&mut buffer) {
                    if n == 0 {
                        return;
                    }
                    all.lock().unwrap().push_str(&String::from_utf8_lossy(&buffer[..n]));
                }
            }));
        }
        let stdin = child.stdin.take();
        let mut sidecar = Sidecar { child, stdin, lines, stdout, stderr, readers, seen: Vec::new() };
        sidecar.send(json!({"hello": {"protocol": 1}}));
        sidecar.next("hello", 5_000);
        sidecar
    }

    fn voice(args: &[&str]) -> Sidecar {
        Sidecar::start(args, "info")
    }

    fn send(&mut self, request: Value) {
        self.send_line(&request.to_string());
    }

    /// One line as it is, JSON or not.
    fn send_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// The next message, within `ms`.
    fn read(&mut self, ms: u64) -> Option<Value> {
        let line = self.lines.recv_timeout(Duration::from_millis(ms)).ok()?;
        self.seen.push(line.clone());
        Some(line)
    }

    /// The fields of the next message named `name`, within `ms`; the ones before it are passed.
    fn next(&mut self, name: &str, ms: u64) -> Value {
        self.next_where(ms, |message| message.get(name).is_some())[name].clone()
    }

    fn next_where(&mut self, ms: u64, wanted: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + Duration::from_millis(ms);
        loop {
            let left = until.saturating_duration_since(Instant::now()).as_millis() as u64;
            match self.read(left.max(1)) {
                Some(message) if wanted(&message) => return message,
                Some(_) => {}
                None => panic!("not within {ms} ms; last seen:\n{}\n{}", self.tail(), self.silence()),
            }
        }
    }

    /// The `error` that comes next, as `(message, fatal, sink)`.
    fn error(&mut self) -> (String, bool, Option<u64>) {
        let error = self.next("error", 3_000);
        (error["message"].as_str().unwrap().to_owned(), error["fatal"].as_bool().unwrap(), error["sink"].as_u64())
    }

    /// Every message within `ms`.
    fn during(&mut self, ms: u64) -> Vec<Value> {
        let until = Instant::now() + Duration::from_millis(ms);
        let mut got = Vec::new();
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match self.read(left.as_millis() as u64 + 1) {
                Some(message) => got.push(message),
                None => break,
            }
        }
        got
    }

    /// The fields of the next `stats` that `wanted` takes, within `ms`.
    fn stats_where(&mut self, ms: u64, wanted: impl Fn(&Value) -> bool) -> Value {
        self.next_where(ms, |m| m.get("stats").is_some_and(&wanted))["stats"].clone()
    }

    fn tail(&self) -> String {
        let from = self.seen.len().saturating_sub(8);
        self.seen[from..].iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
    }

    /// Why nothing came: whether the process is still running, and the end of what it logged.
    fn silence(&mut self) -> String {
        let status = self.child.try_wait().ok().flatten();
        let stderr = self.stderr.lock().unwrap();
        let from = stderr.len().saturating_sub(3000);
        let from = (from..stderr.len()).find(|i| stderr.is_char_boundary(*i)).unwrap_or(stderr.len());
        format!("exit status: {status:?}; the end of stderr:\n{}", &stderr[from..])
    }

    /// `close`: the `closed` it said, its exit status, and how long it took to exit.
    fn close(&mut self) -> (Value, ExitStatus, Duration) {
        let asked = Instant::now();
        self.send(json!({"close": {}}));
        let closed = self.next("closed", 3_000);
        let status = self.exits(3_000);
        (closed, status, asked.elapsed())
    }

    /// Waits for the process to exit by itself, within `ms`.
    fn exits(&mut self, ms: u64) -> ExitStatus {
        let until = Instant::now() + Duration::from_millis(ms);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "still running after {ms} ms");
            wait(5);
        }
    }

    /// Everything written to stdout and stderr, once the process has exited: both are read to
    /// their end first.
    fn logs(&mut self) -> (String, String) {
        assert!(self.child.try_wait().unwrap().is_some(), "still running");
        for reader in self.readers.drain(..) {
            reader.join().unwrap();
        }
        (self.stdout.lock().unwrap().clone(), self.stderr.lock().unwrap().clone())
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The chain's settings. No noise suppression, which would take a steady tone for noise.
fn settings() -> Value {
    json!({"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "off", "gain_control": false, "gate": false, "gate_threshold": 15})
}

fn our_e2ee() -> Value {
    json!({"format": 1, "epoch": 5, "key": b64(&OUR_KEY), "kid": OUR_KID, "counter": OUR_COUNTER, "source": {"tag": 1}})
}

fn open_voice(send: &Value, receive: &Value, input: &str, muted: bool) -> Value {
    json!({"open_voice": {
        "router_rtp_capabilities": caps(),
        "send": {"transport": send, "e2ee": our_e2ee(), "opus": "speech"},
        "receive": {"transport": receive},
        "input": {"device": input},
        "output": {"device": "default"},
        "settings": settings(),
        "volume": 1,
        "muted": muted,
        "deafened": false,
        "video": false}})
}

// ─── The stand-in for the node ───────────────────────────────────

/// One packet as the stand-in got it.
#[derive(Clone, Debug)]
struct Got {
    payload: Vec<u8>,
    ssrc: u32,
    at: Instant,
}

/// A stand-in transport: the router's Opus and its audio extensions, the transport's parameters
/// as the node sends them.
fn stand_in() -> (Rtc, UdpSocket, Value) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let mut exts = ExtensionMap::empty();
    exts.set(1, Extension::RtpMid);
    exts.set(5, Extension::TransportSequenceNumber);
    exts.set(6, Extension::AudioLevel);
    let mut config = Rtc::builder()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .set_rtp_mode(true)
        .set_ice_lite(true)
        .clear_codecs()
        .set_extension_map(exts)
        .set_stats_interval(Some(Duration::from_millis(200)));
    let format = FormatParams { stereo: Some(true), use_inband_fec: Some(true), use_dtx: Some(false), ..Default::default() };
    config.codec_config().add_config(PT.into(), None, RtpCodec::Opus, Frequency::FORTY_EIGHT_KHZ, Some(2), format);
    let mut rtc = config.build(Instant::now());
    rtc.add_local_candidate(Candidate::host(address, "udp").unwrap());
    let (credentials, fingerprint) = {
        let mut api = rtc.direct_api();
        api.set_ice_controlling(false);
        (api.local_ice_credentials(), api.local_dtls_fingerprint().clone())
    };
    let fingerprint = fingerprint.bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    let transport = json!({
        "id": "loopback",
        "ice_parameters": { "usernameFragment": credentials.ufrag, "password": credentials.pass, "iceLite": true },
        "ice_candidates": [{ "foundation": "udpcandidate", "priority": 1, "address": "127.0.0.1", "port": address.port(), "type": "host", "protocol": "udp" }],
        "dtls_parameters": { "role": "auto", "fingerprints": [{ "algorithm": "sha-256", "value": fingerprint }] },
    });
    (rtc, socket, transport)
}

/// Gives a stand-in its peer's DTLS fingerprint and starts it as the DTLS server.
fn accept(rtc: &mut Rtc, dtls_parameters: &Value) {
    let fingerprint = dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
    let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
    let mut api = rtc.direct_api();
    api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
    api.start_dtls(false).unwrap();
}

/// The sender's ufrag in a STUN binding request's USERNAME (`receiver:sender`).
fn stun_remote_ufrag(packet: &[u8]) -> Option<String> {
    if packet.len() < 20 || packet[..2] != [0x00, 0x01] || packet[4..8] != [0x21, 0x12, 0xa4, 0x42] {
        return None;
    }
    let mut at = 20;
    while at + 4 <= packet.len() {
        let kind = u16::from_be_bytes([packet[at], packet[at + 1]]);
        let len = u16::from_be_bytes([packet[at + 2], packet[at + 3]]) as usize;
        let value = packet.get(at + 4..at + 4 + len)?;
        if kind == 0x0006 {
            let text = std::str::from_utf8(value).ok()?;
            return text.split_once(':').map(|(_, sender)| sender.to_string());
        }
        at += 4 + len.div_ceil(4) * 4;
    }
    None
}

/// One stand-in transport on its socket, run a step at a time.
struct Side {
    rtc: Rtc,
    socket: UdpSocket,
    told: bool,
}

impl Side {
    fn new(rtc: Rtc, socket: UdpSocket) -> Side {
        socket.set_nonblocking(true).unwrap();
        Side { rtc, socket, told: false }
    }

    /// Takes new ICE credentials, as the node does for `RestartIce`: its `IceRestarted` answer's
    /// `ice_parameters`.
    fn restart_ice(&mut self) -> Value {
        let creds = IceCreds::new();
        self.rtc.direct_api().set_local_ice_credentials(creds.clone());
        json!({ "usernameFragment": creds.ufrag, "password": creds.pass, "iceLite": true })
    }

    /// Polls, sends, reads what came and hands the timers their due; the packets that came.
    fn step(&mut self, buffer: &mut [u8], got: &mut Vec<RtpPacket>) {
        loop {
            let timeout = loop {
                match self.rtc.poll_output().unwrap() {
                    Output::Timeout(at) => break at,
                    Output::Transmit(transmit) => {
                        let _ = self.socket.send_to(&transmit.contents, transmit.destination);
                    }
                    Output::Event(RtcEvent::RtpPacket(packet)) => got.push(packet),
                    Output::Event(_) => {}
                }
            };
            let now = Instant::now();
            if timeout <= now {
                let _ = self.rtc.handle_input(Input::Timeout(now));
            }
            let local = self.socket.local_addr().unwrap();
            let Ok((len, source)) = self.socket.recv_from(buffer) else {
                return;
            };
            // str0m answers only a peer whose ufrag it was told, which the node does not check:
            // it is taken from the first binding request.
            if !self.told && let Some(ufrag) = stun_remote_ufrag(&buffer[..len]) {
                self.rtc.direct_api().set_remote_ice_credentials(IceCreds { ufrag, pass: String::new() });
                self.told = true;
            }
            if let Ok(receive) = Receive::new(Protocol::Udp, source, local, &buffer[..len]) {
                let _ = self.rtc.handle_input(Input::Receive(Instant::now(), receive));
            }
        }
    }
}

enum NodeCommand {
    /// A transport, by its role: the sidecar's microphone transports (recorded), `receive` (the
    /// sidecar's receive transport, which the peer's packets are relayed to), `peer` (the peer's
    /// microphone).
    Side(&'static str, Box<Side>),
    /// Has a side take new ICE credentials; answers with its `ice_parameters`.
    Restart(&'static str, Sender<Value>),
}

/// The stand-in on a thread of its own.
struct Node {
    commands: Sender<NodeCommand>,
    got: Arc<Mutex<HashMap<&'static str, Vec<Got>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Node {
    fn start() -> Node {
        let (commands, command_rx) = mpsc::channel();
        let got = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (got, stop) = (got.clone(), stop.clone());
            std::thread::spawn(move || run_node(&command_rx, &got, &stop))
        };
        Node { commands, got, stop, thread: Some(thread) }
    }

    fn side(&self, role: &'static str, side: Side) {
        self.commands.send(NodeCommand::Side(role, Box::new(side))).unwrap();
    }

    fn restart(&self, role: &'static str) -> Value {
        let (answer, ice) = mpsc::channel();
        self.commands.send(NodeCommand::Restart(role, answer)).unwrap();
        ice.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn got(&self, role: &str) -> Vec<Got> {
        self.got.lock().unwrap().get(role).cloned().unwrap_or_default()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_node(commands: &Receiver<NodeCommand>, got: &Mutex<HashMap<&'static str, Vec<Got>>>, stop: &AtomicBool) {
    let mut sides: Vec<(&'static str, Box<Side>)> = Vec::new();
    let mut buffer = vec![0u8; 2000];
    while !stop.load(Ordering::Relaxed) {
        for command in commands.try_iter() {
            match command {
                NodeCommand::Side(role, side) => sides.push((role, side)),
                NodeCommand::Restart(role, answer) => {
                    if let Some((_, side)) = sides.iter_mut().find(|(r, _)| *r == role) {
                        let _ = answer.send(side.restart_ice());
                    }
                }
            }
        }
        let mut relay = Vec::new();
        for (role, side) in &mut sides {
            let mut packets = Vec::new();
            side.step(&mut buffer, &mut packets);
            if *role == "peer" {
                relay.extend(packets);
            } else if !packets.is_empty() {
                let at = Instant::now();
                got.lock().unwrap().entry(*role).or_default().extend(packets.iter().map(|p| Got { payload: p.payload.to_vec(), ssrc: *p.header.ssrc, at }));
            }
        }
        // As mediasoup's consumer: the producer's packets as they came, on the consumer's SSRC,
        // the level beside them.
        if let Some((_, receive)) = sides.iter_mut().find(|(role, _)| *role == "receive") {
            for packet in relay {
                let ext = &packet.header.ext_vals;
                let ext_vals = ExtensionValues { audio_level: ext.audio_level, voice_activity: ext.voice_activity, ..Default::default() };
                let write = RtpWrite::new(PT.into(), packet.seq_no, packet.header.timestamp, Instant::now(), packet.payload).marker(packet.header.marker).nackable(false).ext_vals(ext_vals);
                if let Some(stream) = receive.rtc.direct_api().stream_tx(&Ssrc::from(CONSUMER.1)) {
                    stream.write_rtp(write);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A call: `open_voice` sent with `extra` requests written right after it, `voice_opened` read,
/// and the stand-in's sides of both of the sidecar's transports running.
struct Call {
    sidecar: Sidecar,
    node: Node,
    opened: Value,
    peer: Option<MicSession>,
}

impl Call {
    fn open(input: &str, muted: bool, extra: &[Value]) -> Call {
        Call::open_logged("info", input, muted, extra)
    }

    fn open_logged(log: &str, input: &str, muted: bool, extra: &[Value]) -> Call {
        let mut sidecar = Sidecar::start(&["--test-hooks"], log);
        let (mut send, send_socket, send_transport) = stand_in();
        let (mut receive, receive_socket, receive_transport) = stand_in();
        sidecar.send(open_voice(&send_transport, &receive_transport, input, muted));
        for request in extra {
            sidecar.send(request.clone());
        }
        let opened = sidecar.next("voice_opened", 5_000);
        accept(&mut send, &opened["send"]["dtls_parameters"]);
        send.direct_api().declare_media("0".into(), MediaKind::Audio);
        accept(&mut receive, &opened["receive"]["dtls_parameters"]);
        {
            let mut api = receive.direct_api();
            api.declare_media(CONSUMER.0.into(), MediaKind::Audio);
            api.declare_stream_tx(Ssrc::from(CONSUMER.1), None, CONSUMER.0.into(), None);
        }
        let node = Node::start();
        node.side("send", Side::new(send, send_socket));
        node.side("receive", Side::new(receive, receive_socket));
        Call { sidecar, node, opened, peer: None }
    }

    /// Waits for `connected` on both transports.
    fn connected(&mut self) {
        let mut seen = (false, false);
        while seen != (true, true) {
            let connected = self.sidecar.next("connected", 5_000);
            match connected["transport"].as_str() {
                Some("send") => seen.0 = true,
                Some("receive") => seen.1 = true,
                other => panic!("connected on {other:?}"),
            }
        }
    }

    /// The peer's microphone: a session in this process on a stand-in of its own, its packets
    /// relayed to the sidecar as the consumer `CONSUMER`. A steady tone, or 300 ms beeps with DTX
    /// silences between them.
    fn peer(&mut self, beeps: bool) {
        let (mut producer, socket, transport) = stand_in();
        let e2ee = E2eeParams { format: 1, epoch: PEER_EPOCH, key: PEER_KEY, kid: 9, counter: 1, source: SourceBinding { tag: 1, stream_key: None } };
        let (mut mic, opened, _events) = MicSession::open(MicParams { router_rtp_capabilities: caps(), transport, e2ee: Some(e2ee), opus: MicOpus::SPEECH }).unwrap();
        accept(&mut producer, &opened.dtls_parameters);
        producer.direct_api().declare_media("0".into(), MediaKind::Audio);
        self.node.side("peer", Side::new(producer, socket));
        let on = if beeps { Duration::from_millis(300) } else { Duration::from_secs(1) };
        mic.start(Box::new(ToneAudioSource::new(Instant::now()).beeps(440.0, on))).unwrap();
        self.peer = Some(mic);
    }
}

fn add_sink(sink: u32) -> Value {
    json!({"add_sink": {"sink": sink, "client": PEER.to_string(), "kind": "microphone", "rtp_parameters": consumer(CONSUMER.0, CONSUMER.1), "gain": 1, "muted": false}})
}

fn peer_key() -> Value {
    json!({"recv_key": {"sender": PEER.to_string(), "format": 1, "epoch": PEER_EPOCH, "key": b64(&PEER_KEY)}})
}

/// The sink `sink` in `stats`.
fn sink_of(stats: &Value, sink: u64) -> Option<Value> {
    stats["receive"]["sinks"].as_array()?.iter().find(|s| s["sink"] == sink).cloned()
}

/// Opens one of our packets with `key` of `epoch`, bound as the microphone: its kid and counter.
fn opened_by(packet: &[u8], epoch: u8, key: &[u8; 16]) -> Option<(u8, u32)> {
    let mut decryptor = Decryptor::new(4096);
    decryptor.set_key(Format::V1, epoch, key);
    decryptor.decrypt_with_info(Codec::Opus, &Source::mic(), packet).ok().and_then(|(_, info)| info).map(|info| (info.kid, info.counter))
}

// ─── The preview ─────────────────────────────────────────────────

#[test]
fn the_preview_meters_the_test_tone_every_40_ms_with_stats_each_second_and_test_mic_opens_the_output() {
    let mut sidecar = Sidecar::voice(&["--test-hooks"]);
    let hello = sidecar.seen[0]["hello"].clone();
    assert_eq!(hello["voice"], json!({"opus": ["speech", "hifi"], "noise_suppression": ["off", "rnnoise", "standard"], "echo_reference": ["own", "loopback"]}));

    sidecar.send(json!({"devices": {}}));
    let devices = sidecar.next("devices", 5_000);
    assert_eq!(
        devices["inputs"],
        json!([{"id": "test-silence", "name": "Test silence", "default": false}, {"id": "test-slow-tone", "name": "Test slow tone", "default": false}, {"id": "test-tone", "name": "Test tone", "default": true}])
    );
    assert_eq!(devices["outputs"], json!([{"id": "test-output", "name": "Test output", "default": true}]));

    // A session's requests before one.
    for name in ["set_mic", "set_devices", "set_monitor"] {
        sidecar.send(request(name, json!({})));
        assert_eq!(sidecar.error(), (format!("{name} before voice_opened"), false, None));
    }

    sidecar.send(json!({"open_voice_preview": {"input": {"device": "default"}, "settings": settings()}}));
    let opened = sidecar.next("voice_preview_opened", 5_000);
    assert_eq!(opened["input"], json!({"id": "test-tone", "name": "Test tone"}));
    assert_eq!(opened["output"], Value::Null);
    let opened_at = opened["t_ms"].as_f64().unwrap();

    let got = sidecar.during(2_150);
    let levels: Vec<f64> = got.iter().filter_map(|m| m["mic_level"]["t_ms"].as_f64()).collect();
    assert!((50..=56).contains(&levels.len()), "{} mic_level in 2.15 s", levels.len());
    assert!(levels.windows(2).all(|w| (w[1] - w[0]) < 80.0), "a gap between two mic_level");
    let level = got.iter().find_map(|m| m.get("mic_level")).unwrap();
    // The tone at -20 dBFS, as captured.
    assert!((-21.0..-19.0).contains(&level["input_dbfs"].as_f64().unwrap()), "{level}");
    assert_eq!((level["gate_open"].as_bool(), level["gate_gain"].as_f64(), level["threshold"].as_f64()), (Some(true), Some(1.0), Some(15.0)));
    assert!(got.iter().any(|m| m["mic_speaking"]["sound"] == true), "the tone is no sound on the microphone");
    // No device message for the input the answer named.
    assert!(got.iter().all(|m| m.get("mic_device").is_none()));
    let stats: Vec<&Value> = got.iter().filter_map(|m| m.get("stats")).collect();
    assert_eq!(stats.len(), 2, "stats in 2.15 s");
    assert!((stats[0]["t_ms"].as_f64().unwrap() - opened_at - 1000.0).abs() < 100.0, "{}", stats[0]);
    assert_eq!((&stats[1]["mic"], &stats[1]["receive"], &stats[1]["speaker"]), (&Value::Null, &Value::Null, &Value::Null));
    assert_eq!(stats[1]["capture"], json!({"overruns": 0, "reopens": 0}));

    // A second preview, and the call's requests in a preview.
    sidecar.send(json!({"open_voice_preview": {"input": {"device": "default"}, "settings": settings()}}));
    assert_eq!(sidecar.error(), ("open_voice_preview: already open".into(), false, None));
    sidecar.send(json!({"key": {"format": 1, "epoch": 1, "key": b64(&OUR_KEY)}}));
    assert_eq!(sidecar.error(), ("key before voice_opened".into(), false, None));
    for name in [
        "start",
        "set_muted",
        "set_profile",
        "add_sink",
        "add_video_sink",
        "remove_sink",
        "set_stream",
        "set_sink_audio",
        "set_stream_bus",
        "set_output",
        "recv_key",
        "recv_key_remove",
        "restart_ice",
        "test_fail_video",
    ] {
        sidecar.send(request(name, json!({})));
        assert_eq!(sidecar.error(), (format!("{name} before voice_opened"), false, None));
    }

    // Test Mic opens the output, which then has figures.
    sidecar.send(json!({"set_monitor": {"on": true}}));
    let speaker = sidecar.next("speaker_device", 3_000);
    assert_eq!((speaker["state"].as_str(), speaker["id"].as_str(), speaker["name"].as_str()), (Some("open"), Some("test-output"), Some("Test output")));
    let stats = sidecar.stats_where(3_000, |s| s["speaker"]["lead_ms"].is_number());
    assert_eq!(stats["speaker"]["underruns"], 0);

    // The input moved to the silence, told once.
    sidecar.send(json!({"set_devices": {"input": {"device": "test-silence"}}}));
    let mic = sidecar.next("mic_device", 3_000);
    assert_eq!((mic["state"].as_str(), mic["id"].as_str(), mic["name"].as_str()), (Some("open"), Some("test-silence"), Some("Test silence")));
    let level = sidecar.next_where(2_000, |m| m["mic_level"]["input_dbfs"].is_null());
    assert_eq!(level["mic_level"]["output_dbfs"], Value::Null);
    // The input's figures come once a second, so the stats right after the move may still be the
    // ones from before it.
    let stats = sidecar.stats_where(3_000, |s| s["capture"]["reopens"] == 1);
    assert_eq!(stats["capture"]["reopens"], 1);
    sidecar.send(json!({"set_mic": {"gate": true, "gate_threshold": 32.5}}));
    sidecar.next_where(1_000, |m| m["mic_level"]["threshold"] == 32.5);
    sidecar.send(json!({"set_mic": {"gate_threshold": 101}}));
    assert_eq!(sidecar.error(), ("set_mic: gate_threshold is not in 0 to 100".into(), false, None));

    let (closed, status, took) = sidecar.close();
    assert_eq!(closed["reason"], "close");
    assert_eq!(status.code(), Some(0));
    assert!(took < Duration::from_secs(2), "{took:?}");
}

// ─── A device slow to open ───────────────────────────────────────

/// How long the test device `test-slow-tone` takes to open.
const SLOW_OPEN: Duration = Duration::from_millis(2_500);

#[test]
fn an_input_slow_to_open_is_answered_null_within_a_second_told_once_open_and_holds_back_neither_stats_nor_close() {
    let (_send, _send_socket, send) = stand_in();
    let (_receive, _receive_socket, receive) = stand_in();
    let mut sidecar = Sidecar::voice(&["--test-hooks"]);
    let asked = Instant::now();
    sidecar.send(open_voice(&send, &receive, "test-slow-tone", false));
    let opened = sidecar.next("voice_opened", 5_000);
    let answered = asked.elapsed();
    // Answered after the second it waits for the devices, the input still opening.
    assert!(answered < Duration::from_millis(1_800), "answered after {answered:?}");
    assert_eq!(opened["input"], Value::Null);
    assert_eq!(opened["output"], json!({"id": "test-output", "name": "Test output"}));
    // The stats come once a second meanwhile, and the input is told once it opens.
    sidecar.next("stats", 1_500);
    let mic = sidecar.next("mic_device", 4_000);
    assert_eq!((mic["state"].as_str(), mic["id"].as_str(), mic["name"].as_str()), (Some("open"), Some("test-slow-tone"), Some("Test slow tone")));
    assert!(asked.elapsed() >= SLOW_OPEN);
    sidecar.next("mic_level", 1_000);
    let (closed, status, took) = sidecar.close();
    assert_eq!((closed["reason"].as_str(), status.code()), (Some("close"), Some(0)));
    assert!(took < Duration::from_secs(2), "{took:?}");

    // A close written right behind the open, while the input is still opening: honoured within
    // the 2 s of the exit.
    let mut preview = Sidecar::voice(&["--test-hooks"]);
    preview.send(json!({"open_voice_preview": {"input": {"device": "test-slow-tone"}, "settings": settings()}}));
    let (closed, status, took) = preview.close();
    assert_eq!((closed["reason"].as_str(), status.code()), (Some("close"), Some(0)));
    assert!(took < Duration::from_secs(2), "{took:?}");
    let opened = preview.seen.iter().find_map(|m| m.get("voice_preview_opened")).cloned().expect("no voice_preview_opened");
    assert_eq!(opened["input"], Value::Null);
}

// ─── The call ────────────────────────────────────────────────────

#[test]
fn the_microphone_is_sealed_with_its_key_kid_and_counter_bound_as_the_microphone_and_key_replaces_the_key() {
    let mut call = Call::open("default", false, &[]);
    let opened = call.opened.clone();
    let rtp = &opened["send"]["rtp_parameters"];
    assert_eq!(rtp["mid"], "0");
    assert_eq!(rtp["codecs"][0]["parameters"], json!({"minptime": 10, "useinbandfec": 1, "sprop-stereo": 0, "usedtx": 1, "ptime": 20}));
    assert_eq!(rtp["encodings"][0]["maxBitrate"], 96_000);
    assert_eq!(opened["send"]["dtls_parameters"]["role"], "client");
    assert_eq!(opened["receive"]["dtls_parameters"]["role"], "client");
    assert_eq!(opened["input"], json!({"id": "test-tone", "name": "Test tone"}));
    assert_eq!(opened["output"], json!({"id": "test-output", "name": "Test output"}));
    call.connected();
    // Each transport's ICE told with its name.
    for transport in ["send", "receive"] {
        let states: Vec<&str> = call.sidecar.seen.iter().filter(|m| m["ice_state"]["transport"] == transport).filter_map(|m| m["ice_state"]["state"].as_str()).collect();
        assert!(states.contains(&"checking") && states.iter().any(|s| *s == "connected" || *s == "completed"), "{transport}: {states:?}");
    }
    // Nothing is sent before `start`.
    wait(300);
    assert!(call.node.got("send").is_empty());
    call.sidecar.send(json!({"start": {}}));
    wait(600);
    let first = call.node.got("send");
    assert!(first.len() >= 20, "{} packets in 0.6 s", first.len());
    let ssrc = rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
    assert!(first.iter().all(|p| p.ssrc == ssrc));
    for packet in &first {
        let (kid, counter) = opened_by(&packet.payload, 5, &OUR_KEY).expect("our key, bound as the microphone");
        assert_eq!(kid, OUR_KID);
        assert!(counter >= OUR_COUNTER);
    }
    // Not the binding of a stream's audio.
    let mut stream = Decryptor::new(4096);
    stream.set_key(Format::V1, 5, &OUR_KEY);
    assert!(stream.decrypt(Codec::Opus, &Source::stream_audio("1:2:x").unwrap(), &first[0].payload).is_err());

    call.sidecar.send(json!({"key": {"format": 1, "epoch": 6, "key": b64(&NEXT_KEY)}}));
    let asked = Instant::now();
    wait(500);
    let later: Vec<Got> = call.node.got("send").into_iter().filter(|p| p.at > asked + Duration::from_millis(100)).collect();
    assert!(later.len() >= 10, "{} packets after the key", later.len());
    let mut counters = Vec::new();
    for packet in &later {
        assert!(opened_by(&packet.payload, 5, &OUR_KEY).is_none());
        let (kid, counter) = opened_by(&packet.payload, 6, &NEXT_KEY).expect("the next key");
        assert_eq!(kid, OUR_KID);
        counters.push(counter);
    }
    // The counter carries on.
    assert!(counters.windows(2).all(|w| w[1] > w[0]));
    assert!(counters[0] > OUR_COUNTER);

    let stats = call.sidecar.stats_where(3_000, |s| s["mic"]["frames_sent"].as_u64().is_some_and(|n| n > 0));
    assert_eq!((stats["mic"]["opus"].as_str(), stats["mic"]["muted"].as_bool(), stats["mic"]["paused"].as_bool()), (Some("speech"), Some(false), Some(false)));
    assert_eq!(stats["mic"]["frames_dropped_encryption"], 0);
    assert_eq!(stats["receive"]["sinks"], json!([]));
    assert!(stats["speaker"]["lead_ms"].is_number(), "{stats}");

    call.sidecar.send(json!({"start": {}}));
    assert_eq!(call.sidecar.error(), ("start: already started".into(), false, None));
    let (closed, status, took) = call.sidecar.close();
    assert_eq!((closed["reason"].as_str(), status.code()), (Some("close"), Some(0)));
    assert!(took < Duration::from_secs(2), "{took:?}");
}

#[test]
fn muted_nothing_is_sent_while_mic_level_goes_on_and_unmuting_and_muting_again_take_effect_within_60_ms() {
    let mut call = Call::open("default", true, &[json!({"start": {}})]);
    call.connected();
    let got = call.sidecar.during(1_000);
    let levels = got.iter().filter(|m| m.get("mic_level").is_some()).count();
    assert!((22..=27).contains(&levels), "{levels} mic_level in 1 s while muted");
    assert!(call.node.got("send").is_empty(), "sent while muted");
    let stats = call.sidecar.stats_where(2_000, |s| s["mic"].is_object());
    assert_eq!(stats["mic"]["muted"], true);

    call.sidecar.send(json!({"set_muted": {"muted": false}}));
    let unmuted = Instant::now();
    wait(400);
    let sent = call.node.got("send");
    let first = sent.first().expect("nothing sent after unmuting").at;
    assert!(first.saturating_duration_since(unmuted) < Duration::from_millis(60), "the first packet {:?} after unmuting", first - unmuted);

    call.sidecar.send(json!({"set_muted": {"muted": true}}));
    let muted = Instant::now();
    wait(400);
    let after: Vec<Duration> = call.node.got("send").iter().filter(|p| p.at > muted).map(|p| p.at - muted).collect();
    // At most two packets already encoded, none later than they take to arrive.
    assert!(after.len() <= 2, "{} packets after muting: {after:?}", after.len());
    assert!(after.iter().all(|d| *d < Duration::from_millis(60)), "{after:?}");
    let levels = call.sidecar.during(500).iter().filter(|m| m.get("mic_level").is_some()).count();
    assert!(levels >= 10, "{levels} mic_level in 0.5 s after muting");
}

#[test]
fn the_peers_microphone_is_received_opened_decoded_and_counted_and_requests_written_before_voice_opened_take_effect() {
    // The key and the sink written right after `open_voice`, before its answer is read.
    let mut call = Call::open("test-silence", true, &[peer_key(), add_sink(41)]);
    call.connected();
    // Beeps, so DTX silences come between them.
    call.peer(true);
    let talking = call.sidecar.next("remote_talking", 5_000);
    assert_eq!((talking["client"].as_str(), talking["talking"].as_bool()), (Some(PEER.to_string().as_str()), Some(true)));
    let stats = call.sidecar.stats_where(8_000, |s| sink_of(s, 41).is_some_and(|sink| sink["packets"].as_u64().unwrap_or(0) >= 100));
    let sink = sink_of(&stats, 41).unwrap();
    assert_eq!(sink["client"], PEER.to_string());
    assert_eq!(sink["decrypt_drops"], json!({"no_key": 0, "auth": 0, "replay": 0, "no_trailer": 0, "malformed": 0}));
    // Decoded and played; the silences between the beeps are no loss.
    assert_eq!(sink["lost"], 0, "{sink}");
    assert!(sink["target_delay_ms"].as_f64().unwrap() > 0.0, "{sink}");
    assert!(stats["speaker"]["lead_ms"].is_number(), "{stats}");
}

#[test]
fn each_form_of_recv_key_remove_drops_the_frames_of_the_keys_it_names_as_no_key_spares_the_others_and_a_removed_sink_stops_counting() {
    let mut call = Call::open("test-silence", true, &[peer_key(), add_sink(41)]);
    call.connected();
    call.peer(false);
    let no_key = |stats: &Value| sink_of(stats, 41).map_or(0, |s| s["decrypt_drops"]["no_key"].as_u64().unwrap_or(0));
    let packets = |stats: &Value| sink_of(stats, 41).map_or(0, |s| s["packets"].as_u64().unwrap_or(0));
    let start = call.sidecar.stats_where(5_000, |s| packets(s) >= 40);
    assert_eq!(no_key(&start), 0);

    // Beside the peer's key of its epoch: the peer's of another epoch, and another sender's of
    // both. Each form that names none of the peer's frames' key leaves them opening.
    let next_epoch = PEER_EPOCH + 1;
    for (sender, epoch) in [(PEER, next_epoch), (OTHER, PEER_EPOCH), (OTHER, next_epoch)] {
        call.sidecar.send(json!({"recv_key": {"sender": sender.to_string(), "format": 1, "epoch": epoch, "key": b64(&NEXT_KEY)}}));
    }
    let before = call.sidecar.stats_where(3_000, |_| true);
    for spare in [json!({"sender": OTHER.to_string(), "epoch": PEER_EPOCH}), json!({"sender": OTHER.to_string()}), json!({"epoch": next_epoch}), json!({"sender": PEER.to_string(), "epoch": next_epoch})] {
        call.sidecar.send(request("recv_key_remove", spare));
    }
    // Three seconds of frames past the stats before: at least one second after the removes,
    // however late the stats are.
    let after = call.sidecar.stats_where(8_000, |s| packets(s) >= packets(&before) + 150);
    assert_eq!(no_key(&after), 0, "a form dropped a key it did not name");

    let mut dropped = 0;
    for remove in [json!({"sender": PEER.to_string(), "epoch": PEER_EPOCH}), json!({"sender": PEER.to_string()}), json!({"epoch": PEER_EPOCH}), json!({})] {
        call.sidecar.send(request("recv_key_remove", remove.clone()));
        call.sidecar.stats_where(4_000, |s| no_key(s) >= dropped + 25);
        // The key again: the drops end. Their count settles (frames came between two stats and
        // none was dropped), and stays.
        call.sidecar.send(peer_key());
        let until = Instant::now() + Duration::from_secs(8);
        let mut last = call.sidecar.stats_where(2_000, |_| true);
        let settled = loop {
            let next = call.sidecar.stats_where(2_000, |_| true);
            if no_key(&next) == no_key(&last) && packets(&next) > packets(&last) {
                break next;
            }
            assert!(Instant::now() < until, "still dropping with the key back ({remove}): {} then {}", no_key(&last), no_key(&next));
            last = next;
        };
        let later = call.sidecar.stats_where(3_000, |s| packets(s) > packets(&settled));
        assert_eq!(no_key(&later), no_key(&settled), "dropping again with the key back ({remove})");
        dropped = no_key(&later);
    }
    // Removed, the sink leaves the stats; the same consumer added as a new sink counts afresh.
    call.sidecar.send(json!({"remove_sink": {"sink": 41}}));
    call.sidecar.stats_where(3_000, |s| s["receive"]["sinks"] == json!([]));
    call.sidecar.send(json!({"remove_sink": {"sink": 41}}));
    assert_eq!(call.sidecar.error(), ("remove_sink: sink 41 is not added".into(), false, Some(41)));
    call.sidecar.send(add_sink(42));
    let stats = call.sidecar.stats_where(4_000, |s| sink_of(s, 42).is_some_and(|sink| sink["packets"].as_u64().unwrap_or(0) > 0));
    let sink = sink_of(&stats, 42).unwrap();
    assert!(sink["packets"].as_u64().unwrap() < 120, "{sink}");
    assert_eq!(sink["decrypt_drops"]["no_key"], 0);
}

#[test]
fn a_profile_change_moves_sending_to_the_new_session_on_its_transport_and_a_key_given_while_it_waits_reaches_both() {
    let mut call = Call::open("default", false, &[json!({"start": {}})]);
    call.connected();
    wait(300);
    assert!(!call.node.got("send").is_empty());

    let (mut hifi, hifi_socket, hifi_transport) = stand_in();
    let e2ee = json!({"format": 1, "epoch": 5, "key": b64(&OUR_KEY), "kid": 3, "counter": 99_120, "source": {"tag": 1}});
    call.sidecar.send(json!({"set_profile": {"opus": "hifi", "transport": hifi_transport, "e2ee": e2ee.clone()}}));
    let set = call.sidecar.next("profile_set", 3_000);
    assert_eq!(set["opus"], "hifi");
    assert_eq!(set["rtp_parameters"]["codecs"][0]["parameters"], json!({"minptime": 10, "useinbandfec": 1, "sprop-stereo": 1, "usedtx": 0, "ptime": 20}));
    assert_eq!(set["rtp_parameters"]["encodings"][0]["maxBitrate"], 128_000);
    assert_ne!(set["rtp_parameters"]["encodings"][0]["ssrc"], call.opened["send"]["rtp_parameters"]["encodings"][0]["ssrc"]);
    accept(&mut hifi, &set["dtls_parameters"]);
    hifi.direct_api().declare_media("0".into(), MediaKind::Audio);
    call.node.side("hifi", Side::new(hifi, hifi_socket));
    let connected = call.sidecar.next("connected", 5_000);
    assert_eq!(connected["transport"], "send");

    call.sidecar.send(json!({"set_profile": {"opus": "hifi", "transport": {}, "e2ee": e2ee}}));
    assert_eq!(call.sidecar.error(), ("set_profile: a profile change is waiting for start".into(), false, None));
    // The old session still sends, with the key given while the change waits.
    call.sidecar.send(json!({"key": {"format": 1, "epoch": 6, "key": b64(&NEXT_KEY)}}));
    let keyed = Instant::now();
    wait(400);
    let old: Vec<Got> = call.node.got("send").into_iter().filter(|p| p.at > keyed + Duration::from_millis(100)).collect();
    assert!(!old.is_empty(), "the old session stopped before start");
    assert!(old.iter().all(|p| opened_by(&p.payload, 6, &NEXT_KEY).is_some_and(|(kid, _)| kid == OUR_KID)));
    assert!(call.node.got("hifi").is_empty(), "the new session sent before start");

    call.sidecar.send(json!({"start": {}}));
    let started = Instant::now();
    // The input reopens for two channels.
    let mic = call.sidecar.next("mic_device", 3_000);
    assert_eq!((mic["state"].as_str(), mic["id"].as_str()), (Some("open"), Some("test-tone")));
    wait(800);
    let new = call.node.got("hifi");
    assert!(new.len() >= 20, "{} packets on the new transport", new.len());
    // The new session's own kid, with the key given while it waited.
    assert!(new.iter().all(|p| opened_by(&p.payload, 6, &NEXT_KEY).is_some_and(|(kid, counter)| kid == 3 && counter >= 99_120)));
    let late_old = call.node.got("send").iter().filter(|p| p.at > started + Duration::from_millis(100)).count();
    assert_eq!(late_old, 0, "the old session went on sending");
    let stats = call.sidecar.stats_where(3_000, |s| s["mic"]["opus"] == "hifi");
    assert_eq!(stats["mic"]["encoder_bitrate_bps"], 128_000);
    call.sidecar.stats_where(3_000, |s| s["mic"]["opus"] == "hifi" && s["mic"]["frames_sent"].as_u64().is_some_and(|n| n > 0));
}

#[test]
fn restart_ice_on_each_transport_ends_in_one_ice_restart_for_it() {
    let mut call = Call::open("default", false, &[]);
    call.connected();
    for transport in ["send", "receive"] {
        let ice = call.node.restart(transport);
        call.sidecar.send(json!({"restart_ice": {"transport": transport, "ice_parameters": ice}}));
        let restart = call.sidecar.next("ice_restart", 12_000);
        assert_eq!((restart["transport"].as_str(), restart["outcome"].as_str()), (Some(transport), Some("connected")), "{restart}");
    }
    let more = call.sidecar.during(1_500);
    assert!(more.iter().all(|m| m.get("ice_restart").is_none()), "a second ice_restart");
    call.sidecar.send(json!({"restart_ice": {"transport": "video", "ice_parameters": {}}}));
    assert_eq!(call.sidecar.error(), ("restart_ice: transport is neither send nor receive".into(), false, None));
    call.sidecar.send(json!({"restart_ice": {"transport": "send", "ice_parameters": {"password": "x"}}}));
    let (message, fatal, _) = call.sidecar.error();
    assert!(message.starts_with("restart_ice: ") && !fatal, "{message}");
}

#[test]
fn a_call_refuses_as_the_document_words_it_and_goes_on() {
    let mut call = Call::open("default", false, &[]);
    call.connected();
    let refusals = [
        (json!({"open": {}}), "open: not in a voice process", None),
        (json!({"capture": {"screen": {}}}), "capture: not in a voice process", None),
        (json!({"set_max_bitrate": {"bps": 1}}), "set_max_bitrate: not in a voice process", None),
        (json!({"set_codec": {"codec": "H264"}}), "set_codec: not in a voice process", None),
        (json!({"preview": {"fps": 1, "max_width": 16, "max_height": 16}}), "preview: not in a voice process", None),
        (json!({"test_drop_media": {"count": 1}}), "test_drop_media: not in a voice process", None),
        (json!({"test_end_audio": {}}), "test_end_audio: not in a voice process", None),
        (json!({"open_voice": {}}), "open_voice: already open", None),
        (json!({"open_voice_preview": {}}), "open_voice_preview: a call is open", None),
        (json!({"add_sink": {"sink": 7, "client": "x", "kind": "microphone", "rtp_parameters": {}}}), "add_sink: client is not a client id", Some(7)),
        (json!({"add_sink": {"sink": 7, "client": "1", "kind": "stream_audio", "rtp_parameters": {}}}), "add_sink: stream_key is required with kind stream_audio", Some(7)),
        (json!({"add_sink": {"sink": 7, "client": "1", "kind": "webcam", "rtp_parameters": {}}}), "add_sink: kind is neither microphone nor stream_audio", Some(7)),
        (json!({"add_video_sink": {"sink": 57, "client": "1", "kind": "webcam", "rtp_parameters": {}}}), "add_video_sink: this call receives no video", Some(57)),
        (json!({"set_sink_audio": {"sink": 57, "gain": 1}}), "set_sink_audio: sink 57 is not added", Some(57)),
        (json!({"set_stream_bus": {"gain": 1.5, "ramp_ms": 10}}), "set_stream_bus: gain is not in 0 to 1", None),
        (json!({"test_fail_video": {"sink": 57, "part": "sink"}}), "test_fail_video: sink 57 is not a video sink", Some(57)),
        (json!({"recv_key": {"sender": "1", "format": 1, "epoch": 1, "key": "AAEC"}}), "recv_key: key is 3 bytes, expected 16", None),
        (json!({"recv_key": {"sender": "-1", "format": 1, "epoch": 1, "key": b64(&PEER_KEY)}}), "recv_key: sender is not a client id", None),
        (json!({"set_stream": {"client": "1", "gain": 2.5}}), "set_stream: gain is not in 0 to 2", None),
        (json!({"set_output": {"volume": "loud"}}), "set_output: the fields do not fit the message", None),
        (json!({"set_mic": {"noise_suppression": "krisp"}}), "set_mic: noise_suppression is not one hello.voice lists", None),
        (json!({"set_muted": {}}), "set_muted: missing field `muted`", None),
        (json!({"remove_sink": {"sink": 9}}), "remove_sink: sink 9 is not added", Some(9)),
    ];
    for (request, message, sink) in refusals {
        call.sidecar.send(request);
        assert_eq!(call.sidecar.error(), (message.into(), false, sink));
    }
    call.sidecar.send(add_sink(41));
    call.sidecar.send(add_sink(41));
    assert_eq!(call.sidecar.error(), ("add_sink: sink 41 is added already".into(), false, Some(41)));
    call.sidecar.send(add_sink(43));
    assert_eq!(call.sidecar.error(), ("add_sink: sink 41 has mid 3 or SSRC 3000000001 already".into(), false, Some(43)));
    call.sidecar.send(json!({"set_sink_audio": {"sink": 41, "muted": true}}));
    assert_eq!(call.sidecar.error(), ("set_sink_audio: sink 41 is a microphone".into(), false, Some(41)));
    // Still the call: its stats go on, and it closes as one.
    call.sidecar.stats_where(2_000, |s| s["receive"]["sinks"].as_array().is_some_and(|sinks| sinks.len() == 1));
    let (closed, status, _) = call.sidecar.close();
    assert_eq!((closed["reason"].as_str(), status.code()), (Some("close"), Some(0)));
}

#[test]
fn a_refusal_of_any_sink_request_names_no_sink_for_a_number_no_sink_could_have() {
    // Sinks are numbered 1 to 2^32 - 1: an `error` carries `sink` only for a number in that range.
    let mut call = Call::open("default", false, &[]);
    call.connected();
    let requests = [
        json!({"add_sink": {"sink": 0, "client": PEER.to_string(), "kind": "microphone", "rtp_parameters": {}}}),
        json!({"add_video_sink": {"sink": 0, "client": "1", "kind": "webcam", "rtp_parameters": {}}}),
        json!({"set_sink_audio": {"sink": 0, "gain": 1}}),
        json!({"test_fail_video": {"sink": 0, "part": "sink"}}),
        json!({"remove_sink": {"sink": 0}}),
        json!({"remove_sink": {"sink": 4_294_967_296u64}}),
    ];
    let mut refusals = Vec::new();
    for request in requests {
        call.sidecar.send(request);
        refusals.push(call.sidecar.error());
    }
    let naming: Vec<_> = refusals.iter().filter(|(_, _, sink)| sink.is_some()).collect();
    assert!(naming.is_empty(), "refusals that name a sink: {naming:?}\nall: {refusals:#?}");
    let (closed, status, _) = call.sidecar.close();
    assert_eq!((closed["reason"].as_str(), status.code()), (Some("close"), Some(0)));
}

#[test]
fn an_open_voice_that_does_not_fit_is_fatal_and_one_in_the_clear_needs_insecure_plain() {
    let (_send, _send_socket, send) = stand_in();
    let (_receive, _receive_socket, receive) = stand_in();
    let mut missing = open_voice(&send, &receive, "default", false);
    missing["open_voice"]["settings"].as_object_mut().unwrap().remove("gate_threshold");
    let mut plain = open_voice(&send, &receive, "default", false);
    plain["open_voice"]["send"]["e2ee"] = Value::Null;
    let mut no_opus = open_voice(&send, &receive, "default", false);
    no_opus["open_voice"]["router_rtp_capabilities"]["codecs"].as_array_mut().unwrap().retain(|c| c["mimeType"] != "audio/opus");
    for (request, prefix) in [
        (missing, "open_voice: missing field `gate_threshold`"),
        (plain.clone(), "open_voice: e2ee null is refused without --insecure-plain"),
        (no_opus, "open_voice: send: "),
    ] {
        let mut sidecar = Sidecar::voice(&["--test-hooks"]);
        sidecar.send(request);
        let (message, fatal, _) = sidecar.error();
        assert!(message.starts_with(prefix) && fatal, "{message}");
        assert_eq!(sidecar.next("closed", 2_000)["reason"], "error");
        assert_eq!(sidecar.exits(2_000).code(), Some(1));
    }
    // In the clear with the flag, and then no keys.
    let mut sidecar = Sidecar::voice(&["--test-hooks", "--insecure-plain"]);
    sidecar.send(plain);
    let opened = sidecar.next("voice_opened", 5_000)["t_ms"].as_f64().unwrap();
    // Nobody answers its transports: the stats come once a second all the same, with no session
    // counters until a transport connects.
    let got = sidecar.during(2_100);
    let stats: Vec<&Value> = got.iter().filter_map(|m| m.get("stats")).collect();
    assert_eq!(stats.len(), 2);
    assert!((stats[0]["t_ms"].as_f64().unwrap() - opened - 1000.0).abs() < 100.0);
    assert!(stats.iter().all(|s| s["mic"].is_null() && s["receive"].is_null() && s["speaker"].is_object()));
    assert!(got.iter().all(|m| m.get("connected").is_none()));
    sidecar.send(peer_key());
    assert_eq!(sidecar.error(), ("recv_key: the call was opened without e2ee".into(), false, None));
    sidecar.send(json!({"key": {"format": 1, "epoch": 1, "key": b64(&OUR_KEY)}}));
    assert_eq!(sidecar.error(), ("key: the call was opened without e2ee".into(), false, None));
}

#[test]
fn keys_reach_neither_the_logs_at_any_level_nor_any_message() {
    let mut call = Call::open_logged("trace", "default", false, &[peer_key(), add_sink(41), json!({"start": {}})]);
    call.connected();
    call.peer(false);
    call.sidecar.send(json!({"key": {"format": 1, "epoch": 6, "key": b64(&NEXT_KEY)}}));
    // A profile change, with its own key.
    let (_hifi, _hifi_socket, hifi_transport) = stand_in();
    let e2ee = json!({"format": 1, "epoch": 6, "key": b64(&NEXT_KEY), "kid": 3, "counter": 99_120, "source": {"tag": 1}});
    call.sidecar.send(json!({"set_profile": {"opus": "hifi", "transport": hifi_transport, "e2ee": e2ee}}));
    call.sidecar.next("profile_set", 3_000);
    // Refused, each with a key in it.
    call.sidecar.send(json!({"key": {"format": 9, "epoch": 6, "key": b64(&NEXT_KEY)}}));
    call.sidecar.send(json!({"recv_key": {"sender": "1", "format": 1, "epoch": 300, "key": b64(&PEER_KEY)}}));
    call.sidecar.send(json!({"recv_key": {"sender": "x", "format": 1, "epoch": 1, "key": b64(&NEXT_KEY)}}));
    let mut long = PEER_KEY.to_vec();
    long.push(1);
    call.sidecar.send(json!({"recv_key": {"sender": "1", "format": 1, "epoch": 1, "key": b64(&long)}}));
    call.sidecar.send(json!({"recv_key": {"sender": "1", "format": 7, "epoch": 1, "key": b64(&PEER_KEY)}}));
    // A line that is no JSON, a key in it.
    call.sidecar.send_line(&format!("{{\"recv_key\": {{\"key\": \"{}\" no JSON", b64(&PEER_KEY)));
    call.sidecar.stats_where(5_000, |s| sink_of(s, 41).is_some_and(|sink| sink["packets"].as_u64().unwrap_or(0) > 20));
    call.sidecar.send(json!({"recv_key_remove": {}}));
    let (closed, _, _) = call.sidecar.close();
    assert_eq!(closed["reason"], "close");
    let errors = call.sidecar.seen.iter().filter(|m| m.get("error").is_some()).count();
    assert_eq!(errors, 6, "{}", call.sidecar.tail());
    let (stdout, stderr) = call.sidecar.logs();
    assert!(stderr.len() > 100_000, "little was logged: {} bytes", stderr.len());

    // An open_voice that fails, fatally, on its key.
    let (_send, _send_socket, send) = stand_in();
    let (_receive, _receive_socket, receive) = stand_in();
    let mut open = open_voice(&send, &receive, "default", false);
    open["open_voice"]["send"]["e2ee"]["key"] = json!(b64(&long));
    let mut failed = Sidecar::start(&["--test-hooks"], "trace");
    failed.send(open);
    let (message, fatal, _) = failed.error();
    assert!(fatal && message.starts_with("open_voice: "), "{message}");
    assert_eq!(failed.next("closed", 2_000)["reason"], "error");
    failed.exits(2_000);
    let (failed_stdout, failed_stderr) = failed.logs();

    for key in [OUR_KEY, NEXT_KEY, PEER_KEY] {
        let forms = [
            b64(&key),
            b64(&key[..12]),
            b64(&long),
            key.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            key.iter().map(|b| format!("{b:02X}")).collect::<String>(),
            format!("{key:?}"),
        ];
        for form in forms {
            for (written, what) in [(&stderr, "stderr"), (&stdout, "stdout"), (&failed_stderr, "the failed open's stderr"), (&failed_stdout, "the failed open's stdout")] {
                assert!(!written.contains(&form), "a key on {what}: {form}");
            }
        }
    }
}

// ─── Pictures ────────────────────────────────────────────────────
// What the sidecar refuses of pictures, with no GPU asked: its `hello` says every codec is
// decoded in software and surfaces are made, so a video sink is refused only for what the
// request and the router say. A sink that passes every check opens the GPU, which the gate does
// not touch: the pictures themselves are shown outside it.

#[cfg(all(feature = "video", target_os = "linux"))]
fn node_json(name: &str) -> Value {
    let path = format!("{}/../pylon-media/testdata/node/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[cfg(all(feature = "video", target_os = "linux"))]
#[test]
fn a_call_with_pictures_refuses_each_video_sink_it_cannot_take_in_the_documents_words_and_goes_on() {
    let mut sidecar = Sidecar::voice(&["--test-hooks"]);
    let video = sidecar.seen[0]["hello"]["video"].clone();
    assert_eq!(video["surfaces"], true, "{video}");
    let (_send, _send_socket, send) = stand_in();
    let (_receive, _receive_socket, receive) = stand_in();
    let mut open = open_voice(&send, &receive, "default", false);
    open["open_voice"]["router_rtp_capabilities"] = node_json("router_rtp_capabilities.json");
    open["open_voice"]["video"] = json!(true);
    sidecar.send(open);
    sidecar.next("voice_opened", 5_000);

    let stream = node_json("consumer_stream_h264.json");
    let add = |sink: u32, rtp: &Value| json!({"add_video_sink": {"sink": sink, "client": PEER.to_string(), "kind": "stream", "stream_key": "s", "rtp_parameters": rtp}});
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut rtp = stream.clone();
        change(&mut rtp);
        rtp
    };
    let refusals = [
        (changed(&|r| r["codecs"][0]["mimeType"] = json!("video/VP8")), "add_video_sink: VP8 is not received here"),
        (changed(&|r| r["codecs"][0]["mimeType"] = json!("video/H265")), "add_video_sink: H265 is not received here"),
        (changed(&|r| r["codecs"][0]["parameters"]["packetization-mode"] = json!(0)), "add_video_sink: H264 in packetization-mode 0 is not received here"),
        (changed(&|r| drop(r["codecs"].as_array_mut().unwrap().pop())), "add_video_sink: consumer has no RTX"),
        (
            changed(&|r| {
                r["codecs"][0]["payloadType"] = json!(96);
                r["codecs"][1]["parameters"]["apt"] = json!(96);
            }),
            "add_video_sink: consumer payload type 96 is not a video codec the session took from the router",
        ),
    ];
    for (rtp, message) in refusals {
        sidecar.send(add(57, &rtp));
        assert_eq!(sidecar.error(), (message.into(), false, Some(57)));
    }
    sidecar.send(json!({"add_video_sink": {"sink": 57, "client": PEER.to_string(), "kind": "stream", "rtp_parameters": stream}}));
    assert_eq!(sidecar.error(), ("add_video_sink: stream_key is required with kind stream".into(), false, Some(57)));

    // A stream's sound: its numbers are taken, by either kind of sink.
    let sound = node_json("consumer_stream_audio_opus.json");
    sidecar.send(json!({"add_sink": {"sink": 58, "client": PEER.to_string(), "kind": "stream_audio", "stream_key": "s", "rtp_parameters": sound, "gain": 0.8}}));
    sidecar.send(json!({"set_sink_audio": {"sink": 58, "gain": 0.5, "muted": false}}));
    sidecar.send(json!({"set_stream_bus": {"gain": 0.3, "ramp_ms": 150}}));
    sidecar.send(add(58, &stream));
    assert_eq!(sidecar.error(), ("add_video_sink: sink 58 is added already".into(), false, Some(58)));
    sidecar.send(add(59, &changed(&|r| r["mid"] = json!("1"))));
    assert_eq!(sidecar.error(), ("add_video_sink: sink 58 has mid 1 or SSRC 294591491 or 294591492 already".into(), false, Some(59)));
    sidecar.send(json!({"test_fail_video": {"sink": 58, "part": "hardware"}}));
    assert_eq!(sidecar.error(), ("test_fail_video: sink 58 is not a video sink".into(), false, Some(58)));
    sidecar.send(json!({"remove_sink": {"sink": 58}}));
    sidecar.send(json!({"set_sink_audio": {"sink": 58}}));
    assert_eq!(sidecar.error(), ("set_sink_audio: sink 58 is not added".into(), false, Some(58)));
    // Still the call.
    let (closed, status, _) = sidecar.close();
    assert_eq!((closed["reason"].as_str(), status.code()), (Some("close"), Some(0)));
}

#[cfg(all(feature = "video", target_os = "linux"))]
#[test]
fn open_voice_without_its_video_field_is_fatal() {
    // Missing `video` in `open_voice` is fatal; the `hello`-dependent refusals when the sidecar
    // cannot hand pictures out are covered in-process in `voice_host_tests.rs`.
    let mut sidecar = Sidecar::voice(&["--test-hooks"]);
    assert!(sidecar.seen[0]["hello"]["video"]["decode"].as_array().is_some_and(|d| !d.is_empty()));
    let (_send, _send_socket, send) = stand_in();
    let (_receive, _receive_socket, receive) = stand_in();
    let mut open = open_voice(&send, &receive, "default", false);
    open["open_voice"].as_object_mut().unwrap().remove("video");
    sidecar.send(open);
    let (message, fatal, _) = sidecar.error();
    assert_eq!((message.as_str(), fatal), ("open_voice: missing field `video`", true));
    assert_eq!(sidecar.next("closed", 2_000)["reason"], "error");
}
