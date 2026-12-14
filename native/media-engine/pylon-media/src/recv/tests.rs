// The receiving session against a stand-in for the node on loopback: a second str0m, ICE-lite and
// the DTLS server, that sends Opus as the node's consumers do (each consumer's SSRC and mid, the
// router's payload type and extension ids, the sender's audio level beside them) and records the
// feedback it gets back.

use std::{
    net::UdpSocket,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

use serde_json::json;
use str0m::{
    Candidate,
    config::Fingerprint,
    ice::IceCreds,
    net::{Protocol, Receive},
    rtp::{ExtensionValues, RtpWrite, SeqNo},
};

use super::*;
use crate::{
    AudioParams, E2eeParams, ICE_RESTART_LIMIT,
    engine::{Encryption, tests as engine},
    wire::tests::{caps_opus, opus_consumer, with_opus},
};

/// What the test has the stand-in node do.
enum Do {
    /// Makes a consumer on the receive transport: its mid and SSRC.
    Consume(String, u32),
    /// Sends one packet of a consumer. The sequence number is the extended one, as SRTP needs it.
    Send { ssrc: u32, seq: u64, timestamp: u32, marker: bool, payload: Vec<u8> },
    /// Takes new ICE credentials, as the node does for `RestartIce`, and answers with them. Unlike
    /// the node, it no longer takes the old ones.
    RestartIce(Sender<IceCreds>),
}

/// The feedback the stand-in got: NACKs in all, and whether transport-wide feedback came.
#[derive(Clone, Copy, Debug, Default)]
struct Feedback {
    nacks: u64,
    transport_wide: bool,
}

/// The audio level the stand-in sends with the packet of extended sequence number `seq`: each
/// level and both flags in turn, so a receiver that reads them wrong shows it.
fn level_of(seq: u64) -> AudioLevel {
    AudioLevel { dbov: -((seq % 128) as i8), voice: !seq.is_multiple_of(3) }
}

/// The audio-level extension's id for audio in `caps`.
fn audio_level_id(caps: &Value) -> u8 {
    caps["headerExtensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["uri"] == "urn:ietf:params:rtp-hdrext:ssrc-audio-level" && e["kind"] == "audio")
        .and_then(|e| e["preferredId"].as_u64())
        .unwrap() as u8
}

/// The stand-in: the router's Opus and audio extensions, the receive transport's parameters as the
/// node sends them, and the Opus payload type.
fn stand_in(caps: &Value) -> (Rtc, UdpSocket, Value, u8) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let wire = RecvWire::from_router_capabilities(caps).unwrap();
    let mut exts = ExtensionMap::empty();
    exts.set(wire.mid_id.unwrap(), Extension::RtpMid);
    exts.set(wire.twcc_id.unwrap(), Extension::TransportSequenceNumber);
    exts.set(audio_level_id(caps), Extension::AudioLevel);
    let mut config = Rtc::builder()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .set_rtp_mode(true)
        .set_ice_lite(true)
        .clear_codecs()
        .set_extension_map(exts)
        .set_stats_interval(Some(Duration::from_millis(200)));
    add_opus(config.codec_config(), wire.pt);
    let mut rtc = config.build(Instant::now());
    rtc.add_local_candidate(Candidate::host(address, "udp").unwrap());
    let (credentials, fingerprint) = {
        let mut api = rtc.direct_api();
        api.set_ice_controlling(false);
        (api.local_ice_credentials(), api.local_dtls_fingerprint().clone())
    };
    let fingerprint = fingerprint.bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    let transport = json!({
        "id": "loopback-receive",
        "ice_parameters": { "usernameFragment": credentials.ufrag, "password": credentials.pass, "iceLite": true },
        "ice_candidates": [{ "foundation": "udpcandidate", "priority": 1, "address": "127.0.0.1", "port": address.port(), "type": "host", "protocol": "udp" }],
        "dtls_parameters": { "role": "auto", "fingerprints": [{ "algorithm": "sha-256", "value": fingerprint }] },
    });
    (rtc, socket, transport, wire.pt)
}

/// What the path between the session and the stand-in does to datagrams, either way.
#[derive(Default)]
struct PathFault {
    /// Nothing gets through.
    cut: AtomicBool,
    /// Each datagram is lost with this chance, in hundredths of a percent.
    loss: AtomicU32,
}

impl PathFault {
    /// Whether the next datagram is lost; `lottery` is the stand-in's own random state.
    fn drops(&self, lottery: &mut u64) -> bool {
        if self.cut.load(Ordering::Relaxed) {
            return true;
        }
        let loss = u64::from(self.loss.load(Ordering::Relaxed));
        if loss == 0 {
            return false;
        }
        // xorshift64
        *lottery ^= *lottery << 13;
        *lottery ^= *lottery >> 7;
        *lottery ^= *lottery << 17;
        *lottery % 10_000 < loss
    }

    fn set_loss_percent(&self, percent: u32) {
        self.loss.store(percent * 100, Ordering::Relaxed);
    }
}

fn run_stand_in(mut rtc: Rtc, socket: UdpSocket, pt: u8, todo: Receiver<Do>, feedback: Arc<Mutex<Feedback>>, path: Arc<PathFault>, stop: Arc<AtomicBool>) {
    socket.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
    let local = socket.local_addr().unwrap();
    let mut buffer = vec![0u8; 2000];
    let mut told = false;
    let mut nacks: HashMap<Mid, u64> = HashMap::new();
    let mut lottery = 0x9e37_79b9_7f4a_7c15_u64;
    while !stop.load(Ordering::Relaxed) {
        for job in todo.try_iter() {
            let mut api = rtc.direct_api();
            match job {
                Do::Consume(mid, ssrc) => {
                    api.declare_media(mid.as_str().into(), MediaKind::Audio);
                    api.declare_stream_tx(Ssrc::from(ssrc), None, mid.as_str().into(), None);
                }
                Do::Send { ssrc, seq, timestamp, marker, payload } => {
                    let level = level_of(seq);
                    let ext_vals = ExtensionValues { audio_level: Some(level.dbov), voice_activity: Some(level.voice), ..Default::default() };
                    let write = RtpWrite::new(pt.into(), SeqNo::from(seq), timestamp, Instant::now(), payload).marker(marker).nackable(false).ext_vals(ext_vals);
                    api.stream_tx(&Ssrc::from(ssrc)).expect("a consumer of the test").write_rtp(write);
                }
                Do::RestartIce(answer) => {
                    let creds = IceCreds::new();
                    api.set_local_ice_credentials(creds.clone());
                    let _ = answer.send(creds);
                }
            }
        }
        let timeout = loop {
            match rtc.poll_output().unwrap() {
                Output::Timeout(at) => break at,
                // What it sends crosses the path, which may lose it.
                Output::Transmit(transmit) => {
                    if !path.drops(&mut lottery) {
                        let _ = socket.send_to(&transmit.contents, transmit.destination);
                    }
                }
                Output::Event(RtcEvent::MediaEgressStats(stats)) => {
                    nacks.insert(stats.mid, stats.nacks);
                    feedback.lock().unwrap().nacks = nacks.values().sum();
                }
                // The loss of what it sent comes from the transport-wide feedback alone.
                Output::Event(RtcEvent::PeerStats(stats)) if stats.egress_loss_fraction.is_some() => feedback.lock().unwrap().transport_wide = true,
                Output::Event(_) => {}
            }
        };
        if let Ok((len, source)) = socket.recv_from(&mut buffer)
            && !path.drops(&mut lottery)
        {
            // str0m answers only a peer whose ufrag it was told, which the node does not check:
            // it is taken from the session's first binding request.
            if !told && let Some(ufrag) = engine::stun_remote_ufrag(&buffer[..len]) {
                rtc.direct_api().set_remote_ice_credentials(IceCreds { ufrag, pass: String::new() });
                told = true;
            }
            if let Ok(receive) = Receive::new(Protocol::Udp, source, local, &buffer[..len]) {
                rtc.handle_input(Input::Receive(Instant::now(), receive)).unwrap();
            }
        }
        let now = Instant::now();
        if timeout <= now {
            rtc.handle_input(Input::Timeout(now)).unwrap();
        }
    }
}

/// A session opened toward a running stand-in.
struct Loopback {
    session: RecvSession,
    events: Receiver<RecvEvent>,
    packets: Receiver<ReceivedAudio>,
    todo: Sender<Do>,
    feedback: Arc<Mutex<Feedback>>,
    /// What the path between the session and the stand-in does to what crosses it.
    path: Arc<PathFault>,
    stop: Arc<AtomicBool>,
    node: Option<JoinHandle<()>>,
}

impl Loopback {
    fn open(caps: Value, e2ee: bool) -> Loopback {
        Loopback::open_on(caps, e2ee, PathFault::default())
    }

    /// Opened with the path as `path` has it from the session's first datagram.
    fn open_on(caps: Value, e2ee: bool, path: PathFault) -> Loopback {
        let (mut rtc, socket, transport, pt) = stand_in(&caps);
        let (session, opened, events, packets) = RecvSession::open(RecvParams { router_rtp_capabilities: caps, transport, e2ee }).unwrap();
        assert_eq!(opened.dtls_parameters["role"], "client");
        let fingerprint = opened.dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
        let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        {
            let mut api = rtc.direct_api();
            api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
            api.start_dtls(false).unwrap();
        }
        let (todo, jobs) = mpsc::channel();
        let feedback = Arc::new(Mutex::new(Feedback::default()));
        let path = Arc::new(path);
        let stop = Arc::new(AtomicBool::new(false));
        let node = {
            let (feedback, path, stop) = (feedback.clone(), path.clone(), stop.clone());
            std::thread::spawn(move || run_stand_in(rtc, socket, pt, jobs, feedback, path, stop))
        };
        Loopback { session, events, packets, todo, feedback, path, stop, node: Some(node) }
    }

    /// The next event `wanted` takes, within 5 s.
    fn event(&self, wanted: impl Fn(&RecvEvent) -> bool) -> RecvEvent {
        self.event_within(Duration::from_secs(5), wanted)
    }

    /// The next event `wanted` takes, within `limit`.
    fn event_within(&self, limit: Duration, wanted: impl Fn(&RecvEvent) -> bool) -> RecvEvent {
        let deadline = Instant::now() + limit;
        loop {
            match self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) if wanted(&event) => break event,
                Ok(RecvEvent::Closed(reason)) => panic!("closed: {reason:?}"),
                Ok(_) => {}
                Err(error) => panic!("no such event: {error}"),
            }
        }
    }

    /// The events that came by now.
    fn events_so_far(&self) -> Vec<RecvEvent> {
        self.events.try_iter().collect()
    }

    fn connected(&self) {
        self.event(|e| *e == RecvEvent::Connected);
    }

    /// The next statistics `wanted` takes.
    fn stats(&self, wanted: impl Fn(&RecvStats) -> bool) -> RecvStats {
        match self.event(|e| matches!(e, RecvEvent::Stats(stats) if wanted(stats))) {
            RecvEvent::Stats(stats) => stats,
            _ => unreachable!(),
        }
    }

    /// A consumer with these RTP parameters, on the session and on the node.
    fn consume(&mut self, rtp: Value, e2ee: Option<SinkE2ee>) -> SinkId {
        let (mid, ssrc) = (rtp["mid"].as_str().unwrap().to_string(), rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32);
        let sink = self.session.add_audio_sink(AudioSinkParams { rtp_parameters: rtp, e2ee }).unwrap();
        self.todo.send(Do::Consume(mid, ssrc)).unwrap();
        sink
    }

    fn send(&self, ssrc: u32, seq: u64, timestamp: u32, marker: bool, payload: Vec<u8>) {
        self.todo.send(Do::Send { ssrc, seq, timestamp, marker, payload }).unwrap();
    }

    /// Packets handed out until none came for 500 ms.
    fn drain(&self) -> Vec<ReceivedAudio> {
        let mut got = Vec::new();
        while let Ok(packet) = self.packets.recv_timeout(Duration::from_millis(500)) {
            got.push(packet);
        }
        got
    }

    /// Has the stand-in take new ICE credentials, as the node does for `RestartIce`: its
    /// `IceRestarted` answer's `ice_parameters`.
    fn restart_node(&self) -> Value {
        let (answer, creds) = mpsc::channel();
        self.todo.send(Do::RestartIce(answer)).unwrap();
        let creds = creds.recv_timeout(Duration::from_secs(5)).unwrap();
        json!({ "usernameFragment": creds.ufrag, "password": creds.pass, "iceLite": true })
    }

    /// The outcome of the next ICE restart that ends, and how long after `since` it came.
    fn restart_outcome(&self, since: Instant) -> (IceRestartOutcome, Duration) {
        match self.event(|e| matches!(e, RecvEvent::IceRestart(_))) {
            RecvEvent::IceRestart(outcome) => (outcome, since.elapsed()),
            _ => unreachable!(),
        }
    }

    fn feedback(&self) -> Feedback {
        *self.feedback.lock().unwrap()
    }

    /// Stops the stand-in and closes the session: the events left.
    fn close(mut self) -> Vec<RecvEvent> {
        self.stop.store(true, Ordering::Relaxed);
        self.node.take().unwrap().join().unwrap();
        self.session.close();
        self.events.try_iter().collect()
    }
}

/// Lets a command reach the session's thread before what depends on it is sent.
fn settle() {
    std::thread::sleep(Duration::from_millis(50));
}

/// One packet as the stand-in sent it: extended sequence number, timestamp, marker, payload.
type Sent = (u64, u32, bool, Vec<u8>);

/// Whether `got` are `sent` in order with some left out (UDP on a loaded machine's loopback loses
/// some too), each exactly as sent. The number left out.
fn in_order(got: &[&ReceivedAudio], sent: &[Sent]) -> Result<usize, String> {
    let mut at = 0;
    for packet in got {
        assert_eq!(packet.seq, packet.extended_seq as u16, "{packet:?}");
        let fields = (packet.extended_seq, packet.timestamp, packet.marker, packet.data.clone());
        let Some(offset) = sent[at..].iter().position(|s| *s == fields) else {
            return Err(format!("{packet:?} is not one sent after {at}"));
        };
        at += offset + 1;
    }
    Ok(sent.len() - got.len())
}

/// An Opus packet that says which it is.
fn opus(tag: u8, n: u64) -> Vec<u8> {
    vec![0xfc, tag, n as u8, (n >> 8) as u8, 0x11, 0x22, 0x33]
}

#[test]
fn each_sinks_packets_come_out_in_arrival_order_with_their_rtp_fields() {
    let mut lo = Loopback::open(caps_opus(), false);
    // Two remote speakers. b's consumer does not list the audio level, which the node writes only
    // on a consumer that does: the stand-in writes it anyway, and the session hands out none.
    let a = lo.consume(opus_consumer("0", 1111), None);
    let mut without_level = opus_consumer("1", 2222);
    without_level["headerExtensions"].as_array_mut().unwrap().retain(|e| e["uri"] != "urn:ietf:params:rtp-hdrext:ssrc-audio-level");
    let b = lo.consume(without_level, None);
    assert_ne!(a, b);
    lo.connected();
    settle();
    // Interleaved; a's sequence numbers wrap, b's timestamps do. Only the first of each is marked.
    let (mut sent_a, mut sent_b) = (Vec::new(), Vec::new());
    for n in 0..40u64 {
        let packet_a: Sent = (65_520 + n, 1_000 + 960 * n as u32, n == 0, opus(1, n));
        let packet_b: Sent = (100 + n, (u32::MAX - 5_000).wrapping_add(960 * n as u32), n == 0, opus(2, n));
        lo.send(1111, 65_520 + n, packet_a.1, packet_a.2, packet_a.3.clone());
        lo.send(2222, 100 + n, packet_b.1, packet_b.2, packet_b.3.clone());
        sent_a.push(packet_a);
        sent_b.push(packet_b);
        std::thread::sleep(Duration::from_millis(2));
    }
    let got = lo.drain();
    let of = |sink| got.iter().filter(|p| p.sink == sink).collect::<Vec<_>>();
    let (got_a, got_b) = (of(a), of(b));
    assert_eq!(got_a.len() + got_b.len(), got.len());
    let lost = (in_order(&got_a, &sent_a).unwrap(), in_order(&got_b, &sent_b).unwrap());
    assert!(lost.0 + lost.1 <= 4, "{lost:?}");
    // In the order they arrived.
    assert!(got.windows(2).all(|w| w[1].arrival >= w[0].arrival));
    // a's extended sequence numbers carry on past the wrap; its levels are as sent, b's absent.
    assert!(got_a.last().unwrap().extended_seq > 65_535);
    assert!(got_a.iter().all(|p| p.audio_level == Some(level_of(p.extended_seq))), "{got_a:?}");
    assert!(got_b.iter().all(|p| p.audio_level.is_none()), "{got_b:?}");

    let stats = lo.stats(|stats| stats.sinks.len() == 2 && stats.sinks.iter().map(|s| s.packets).sum::<u64>() == got.len() as u64);
    assert_eq!(stats.sinks.iter().map(|s| s.sink).collect::<Vec<_>>(), vec![a, b]);
    for (sink, mine) in stats.sinks.iter().zip([&got_a, &got_b]) {
        assert_eq!(sink.bytes, mine.iter().map(|p| p.data.len() as u64).sum::<u64>());
        assert_eq!(sink.decrypt_drops, DecryptDrops::default());
    }
    assert!(stats.dtls_version.is_some());

    // A sink removed: nothing more of it, the other goes on.
    lo.session.remove_sink(a).unwrap();
    settle();
    for n in 40..45u64 {
        lo.send(1111, 65_520 + n, 1_000 + 960 * n as u32, false, opus(1, n));
        lo.send(2222, 100 + n, (u32::MAX - 5_000).wrapping_add(960 * n as u32), false, opus(2, n));
    }
    let after = lo.drain();
    assert!(!after.is_empty() && after.iter().all(|p| p.sink == b), "{after:?}");
    let stats = lo.stats(|_| true);
    assert_eq!(stats.sinks.iter().map(|s| s.sink).collect::<Vec<_>>(), vec![b]);

    // Its mid and SSRC are free again; b's are not.
    assert!(lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("1", 3333), e2ee: None }).is_err());
    assert!(lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("2", 2222), e2ee: None }).is_err());
    let again = lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("0", 1111), e2ee: None }).unwrap();
    assert!(again != a && again != b);
    assert_eq!(lo.session.remove_sink(a), Err(Error::InvalidState("no such sink")));
    // Nothing to do with keys in the clear.
    let mic = SinkE2ee { sender: 1, source: SourceBinding { tag: 1, stream_key: None } };
    assert!(matches!(lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("5", 5555), e2ee: Some(mic) }), Err(Error::InvalidState(_))));
    assert!(matches!(lo.session.set_key(1, 1, 0, [0; KEY_LEN]), Err(Error::InvalidState(_))));
    assert!(matches!(lo.session.remove_key(1, 0), Err(Error::InvalidState(_))));

    let events = lo.close();
    assert_eq!(events.last(), Some(&RecvEvent::Closed(CloseReason::Requested)));
    assert!(!events.iter().any(|e| matches!(e, RecvEvent::Error { .. })), "{events:?}");
}

/// The engine's sealing of a stream's audio: kid 7, from counter `counter`, under `epoch`.
fn engine_sealing(counter: u32, epoch: u8, key: [u8; KEY_LEN]) -> Encryption {
    let e2ee = E2eeParams { format: 1, epoch, key, kid: 7, counter, source: SourceBinding { tag: 3, stream_key: Some("1:2:abc".into()) } };
    let mut encryption = Encryption::new(&e2ee).unwrap();
    encryption.audio = Some(e2ee.source.to_stream_audio().unwrap());
    encryption
}

#[test]
fn encrypted_packets_open_with_their_senders_keys_through_a_key_change_and_the_rest_are_counted() {
    let v1 = pylon_e2ee::Format::from_id(1).unwrap();
    let mut lo = Loopback::open(caps_opus(), true);
    // Sender 11's microphone, sealed by its own process (kid 0); sender 22's stream audio, sealed
    // by its native engine; sender 33's microphone, whose keys never come.
    let mic = |sender| SinkE2ee { sender, source: SourceBinding { tag: 1, stream_key: None } };
    let a = lo.consume(opus_consumer("0", 1111), Some(mic(11)));
    let b = lo.consume(opus_consumer("1", 2222), Some(SinkE2ee { sender: 22, source: SourceBinding { tag: 4, stream_key: Some("1:2:abc".into()) } }));
    let c = lo.consume(opus_consumer("2", 3333), Some(mic(33)));
    lo.session.set_key(11, 1, 0, [11; KEY_LEN]).unwrap();
    lo.session.set_key(22, 1, 0, [22; KEY_LEN]).unwrap();
    lo.connected();
    settle();

    let mut own = pylon_e2ee::Encryptor::new(0, 50);
    own.set_key(v1, 0, &[11; KEY_LEN]);
    let seal_a = |own: &mut pylon_e2ee::Encryptor, n: u64| own.encrypt(pylon_e2ee::Codec::Opus, &pylon_e2ee::Source::mic(), &opus(1, n)).unwrap();
    let mut engine_b = engine_sealing(9_000, 0, [22; KEY_LEN]);
    // Sender 33 seals with its key, which the listener never gets.
    let mut own_c = pylon_e2ee::Encryptor::new(0, 0);
    own_c.set_key(v1, 0, &[33; KEY_LEN]);
    let (mut seq_a, mut seq_b, mut seq_c) = (500u64, 65_530u64, 7u64);
    let mut send_a = |lo: &Loopback, payload: Vec<u8>| {
        lo.send(1111, seq_a, 960 * seq_a as u32, false, payload);
        seq_a += 1;
    };

    // Epoch 0 on a and b, and on c with no key.
    for n in 0..5 {
        send_a(&lo, seal_a(&mut own, n));
        lo.send(2222, seq_b, 0, false, engine_b.seal_audio(&opus(2, n)).unwrap().unwrap());
        seq_b += 1;
        lo.send(3333, seq_c, 0, false, seal_a(&mut own_c, n));
        seq_c += 1;
    }
    // Sealed before the key change, sent after it.
    let late = seal_a(&mut own, 5);
    let later = seal_a(&mut own, 6);
    // The key change: the receiver has epoch 1 first, the senders send under it after.
    lo.session.set_key(11, 1, 1, [12; KEY_LEN]).unwrap();
    lo.session.set_key(22, 1, 1, [23; KEY_LEN]).unwrap();
    settle();
    own.set_key(v1, 1, &[12; KEY_LEN]);
    engine_b = engine_sealing(9_100, 1, [23; KEY_LEN]);
    let first_of_epoch_1 = seal_a(&mut own, 7);
    send_a(&lo, first_of_epoch_1.clone());
    send_a(&lo, late);
    for n in 5..8 {
        lo.send(2222, seq_b, 0, false, engine_b.seal_audio(&opus(2, n)).unwrap().unwrap());
        seq_b += 1;
    }
    settle();
    // The old epoch retired: what is still on its way under it no longer opens.
    lo.session.remove_key(11, 0).unwrap();
    settle();
    send_a(&lo, later);
    // A modified packet, a packet again under a new RTP sequence number, one in the clear.
    let mut forged = seal_a(&mut own, 8);
    forged[2] ^= 1;
    send_a(&lo, forged);
    send_a(&lo, first_of_epoch_1);
    send_a(&lo, opus(1, 9));
    // A's packet on b's consumer: not sealed by b's sender.
    lo.send(2222, seq_b, 0, false, seal_a(&mut own, 10));
    seq_b += 1;
    // Empty: nothing to open, handed out as it came.
    send_a(&lo, Vec::new());
    send_a(&lo, seal_a(&mut own, 11));
    lo.send(2222, seq_b, 0, false, engine_b.seal_audio(&opus(2, 8)).unwrap().unwrap());

    let got = lo.drain();
    let data_of = |sink| got.iter().filter(|p| p.sink == sink).map(|p| p.data.clone()).collect::<Vec<_>>();
    let mut a_expected: Vec<Vec<u8>> = (0..5).map(|n| opus(1, n)).collect();
    a_expected.extend([opus(1, 7), opus(1, 5), Vec::new(), opus(1, 11)]);
    assert_eq!(data_of(a), a_expected);
    assert_eq!(data_of(b), (0..9).map(|n| opus(2, n)).collect::<Vec<_>>());
    assert!(data_of(c).is_empty());

    // Every packet that came, the ones handed out and the ten dropped.
    let stats = lo.stats(|stats| stats.sinks.iter().map(|s| s.packets).sum::<u64>() == got.len() as u64 + 10);
    let drops = |sink| stats.sinks.iter().find(|s| s.sink == sink).unwrap().decrypt_drops;
    assert_eq!(drops(a), DecryptDrops { no_key: 1, auth: 1, replay: 1, no_trailer: 1, malformed: 0 });
    assert_eq!(drops(b), DecryptDrops { auth: 1, ..Default::default() });
    assert_eq!(drops(c), DecryptDrops { no_key: 5, ..Default::default() });

    // A sink with E2EE needs its sender and an audio source.
    assert!(matches!(lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("5", 5555), e2ee: None }), Err(Error::InvalidParameters(_))));
    for (tag, stream_key) in [(2, None), (3, Some("1:2:abc".to_string())), (4, None)] {
        let e2ee = SinkE2ee { sender: 1, source: SourceBinding { tag, stream_key } };
        assert!(lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("5", 5555), e2ee: Some(e2ee) }).is_err(), "{tag}");
    }
    assert!(lo.session.set_key(11, 9, 2, [0; KEY_LEN]).is_err());
    let events = lo.close();
    assert_eq!(events.last(), Some(&RecvEvent::Closed(CloseReason::Requested)));
}

#[test]
fn nacks_and_transport_wide_feedback_go_only_to_a_consumer_that_takes_them() {
    for (nack, transport_cc) in [(true, true), (false, false)] {
        let mut rtp = opus_consumer("0", 4444);
        let mut feedback = Vec::new();
        if nack {
            feedback.push(json!({ "type": "nack", "parameter": "" }));
        }
        if transport_cc {
            feedback.push(json!({ "type": "transport-cc", "parameter": "" }));
        }
        rtp["codecs"][0]["rtcpFeedback"] = json!(feedback);
        let mut lo = Loopback::open(caps_opus(), false);
        lo.consume(rtp, None);
        lo.connected();
        settle();
        // Two packets missing.
        for seq in (1_000..1_060u64).filter(|seq| ![1_010, 1_030].contains(seq)) {
            lo.send(4444, seq, 960 * seq as u32, false, opus(4, seq));
            std::thread::sleep(Duration::from_millis(5));
        }
        let got = lo.drain();
        assert!(got.len() >= 50, "{}", got.len());
        std::thread::sleep(Duration::from_millis(500));
        let seen = lo.feedback();
        assert_eq!(seen.nacks > 0, nack, "{nack} {transport_cc}: {seen:?}");
        assert_eq!(seen.transport_wide, transport_cc, "{nack} {transport_cc}: {seen:?}");
        // The stats come once a second: the first after the feedback may be from before it.
        let stats = lo.stats(|stats| !nack || stats.sinks[0].nacks > 0);
        assert_eq!(stats.sinks[0].nacks > 0, nack, "{stats:?}");
        lo.close();
    }
}

#[test]
fn the_engines_sealed_frames_relayed_by_a_stand_in_open_in_the_receiving_session() {
    // The node's router, which both ends know: the engine's test router with Opus at 111.
    let caps = with_opus(engine::router_with_high());
    let mut asked = engine::params();
    asked.router_rtp_capabilities = caps.clone();
    asked.e2ee = Some(engine::stream_e2ee());
    asked.audio = Some(AudioParams::default());
    let mut sharer = engine::Session::open(asked, &[111]);
    let source = engine::Numbered::new(1500);
    let made = engine::Numbered { packets: source.packets.clone() };
    sharer.engine.start_audio(Box::new(source)).unwrap();

    // The listener: the sharer is sender 9 to it, its audio the stream audio of stream "s".
    let mut lo = Loopback::open(caps, true);
    let mut rtp = opus_consumer("0", 7777);
    rtp["codecs"][0]["payloadType"] = json!(111);
    let sink = lo.consume(rtp, Some(SinkE2ee { sender: 9, source: SourceBinding { tag: 4, stream_key: Some("s".into()) } }));
    let e2ee = engine::stream_e2ee();
    lo.session.set_key(9, e2ee.format, e2ee.epoch, e2ee.key).unwrap();
    lo.connected();
    settle();

    // The node forwards each packet on the consumer's own SSRC, its sequence number and
    // timestamp as they came (a consumer moves them by a constant), its payload untouched.
    let mut relayed: Vec<Sent> = Vec::new();
    while relayed.len() < 50 {
        let packet = sharer.next();
        if packet.pt != 111 {
            continue;
        }
        lo.send(7777, u64::from(packet.seq), packet.timestamp, packet.marker, packet.payload.clone());
        relayed.push((u64::from(packet.seq), packet.timestamp, packet.marker, packet.payload));
    }
    let got = lo.drain();
    assert!(got.len() >= 45 && got.iter().all(|p| p.sink == sink), "{}", got.len());
    // Each opened to a packet the source made, in the order it made them, on the RTP fields the
    // engine sent it with.
    let numbers: Vec<usize> = got.iter().map(|p| made.number_of(&p.data).expect("a packet the source made")).collect();
    assert!(numbers.windows(2).all(|n| n[1] > n[0]), "{numbers:?}");
    for packet in &got {
        let at = relayed.iter().position(|r| r.0 as u16 == packet.seq).expect("a relayed sequence number");
        assert_eq!((packet.timestamp, packet.marker), (relayed[at].1, relayed[at].2));
        assert_eq!(packet.audio_level, Some(level_of(relayed[at].0)));
    }
    let stats = lo.stats(|s| s.sinks[0].packets == got.len() as u64);
    assert_eq!(stats.sinks[0].decrypt_drops.total(), 0);
    sharer.close();
    lo.close();
}

#[test]
fn a_panic_on_the_sessions_thread_is_an_error_and_a_close() {
    let mut lo = Loopback::open(caps_opus(), false);
    lo.session.send(Command::Panic).unwrap();
    let error = lo.event(|e| matches!(e, RecvEvent::Error { .. }));
    assert_eq!(error, RecvEvent::Error { message: "panic: a bug on the session's thread".into(), fatal: true });
    assert_eq!(lo.events.recv_timeout(Duration::from_secs(5)), Ok(RecvEvent::Closed(CloseReason::Error)));
    // The session's calls say it has stopped.
    assert_eq!(lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("0", 1), e2ee: None }), Err(Error::Closed));
    lo.close();
}

#[test]
fn dropping_the_session_closes_it() {
    let lo = Loopback::open(caps_opus(), true);
    lo.connected();
    let Loopback { session, events, stop, node, .. } = lo;
    drop(session);
    assert_eq!(events.iter().last(), Some(RecvEvent::Closed(CloseReason::Requested)));
    stop.store(true, Ordering::Relaxed);
    node.unwrap().join().unwrap();
}

#[test]
fn parameters_it_cannot_use_are_errors() {
    let (_rtc, _socket, transport, _) = stand_in(&caps_opus());
    let open = |caps: Value, transport: Value| RecvSession::open(RecvParams { router_rtp_capabilities: caps, transport, e2ee: false }).map(|_| ());
    // A router without Opus: the test data's video-only one.
    let video_only: Value = serde_json::from_str(include_str!("../../testdata/router_rtp_capabilities.json")).unwrap();
    assert!(matches!(open(video_only, transport.clone()), Err(Error::InvalidParameters(m)) if m.contains("Opus")));
    let mut no_candidates = transport.clone();
    no_candidates["ice_candidates"] = json!([]);
    assert!(open(caps_opus(), no_candidates).is_err());
    assert!(open(caps_opus(), transport).is_ok());
}

#[test]
fn a_connected_silent_session_wakes_only_for_its_timers_and_packets() {
    let lo = Loopback::open(caps_opus(), false);
    lo.connected();
    // Past the handshake's retransmissions.
    std::thread::sleep(Duration::from_millis(500));
    let window = Duration::from_secs(3);
    let before = lo.session.passes.load(Ordering::Relaxed);
    std::thread::sleep(window);
    let per_second = (lo.session.passes.load(Ordering::Relaxed) - before) as f64 / window.as_secs_f64();
    eprintln!("idle loop passes per second: {per_second:.0}");
    assert!(per_second < 200.0, "{per_second:.0} passes a second");
    lo.close();
}

#[test]
fn a_command_to_an_idle_session_is_handled_at_once_and_close_returns_at_once() {
    let mut lo = Loopback::open(caps_opus(), false);
    lo.connected();
    std::thread::sleep(Duration::from_millis(300));
    let mut slowest = Duration::ZERO;
    for n in 0..10u64 {
        // At different points between the session's timers.
        std::thread::sleep(Duration::from_millis(20 + 37 * n % 100));
        let (answer, handled) = mpsc::channel();
        let sent = Instant::now();
        lo.session.send(Command::Ping(answer)).unwrap();
        let at = handled.recv_timeout(Duration::from_secs(2)).expect("the command handled");
        slowest = slowest.max(at.saturating_duration_since(sent));
    }
    assert!(slowest < Duration::from_millis(20), "{slowest:?}");

    std::thread::sleep(Duration::from_millis(150));
    let closing = Instant::now();
    lo.session.close();
    let took = closing.elapsed();
    assert!(took < Duration::from_millis(20), "{took:?}");
    let events = lo.close();
    assert_eq!(events.last(), Some(&RecvEvent::Closed(CloseReason::Requested)));
}

/// Sends sender 11's microphone frame `n`, sealed by its own process, as packet `seq`.
fn send_sealed(lo: &Loopback, own: &mut pylon_e2ee::Encryptor, seq: u64, n: u64) {
    let sealed = own.encrypt(pylon_e2ee::Codec::Opus, &pylon_e2ee::Source::mic(), &opus(1, n)).unwrap();
    lo.send(1111, seq, 960 * seq as u32, false, sealed);
    std::thread::sleep(Duration::from_millis(2));
}

#[test]
fn a_cut_path_carries_packets_again_after_an_ice_restart_on_the_same_srtp_and_frame_keys() {
    restart::TEST_TIMING.set(Some(restart::QUICK_STUN));
    let mut lo = Loopback::open(caps_opus(), true);
    let mic = SinkE2ee { sender: 11, source: SourceBinding { tag: 1, stream_key: None } };
    let sink = lo.consume(opus_consumer("0", 1111), Some(mic));
    lo.session.set_key(11, 1, 0, [11; KEY_LEN]).unwrap();
    lo.connected();
    settle();
    let mut own = pylon_e2ee::Encryptor::new(0, 50);
    own.set_key(pylon_e2ee::Format::from_id(1).unwrap(), 0, &[11; KEY_LEN]);
    // The sequence numbers wrap while the path is cut, so SRTP's rollover counter moves on with
    // packets the session never sees.
    let seq = |n: u64| 65_500 + n;
    for n in 0..20 {
        send_sealed(&lo, &mut own, seq(n), n);
    }
    let before = lo.drain();

    lo.path.cut.store(true, Ordering::Relaxed);
    for n in 20..60 {
        send_sealed(&lo, &mut own, seq(n), n);
    }
    lo.event(|e| *e == RecvEvent::IceState(IceState::Disconnected));
    lo.path.cut.store(false, Ordering::Relaxed);

    let ice = lo.restart_node();
    let asked = Instant::now();
    lo.session.restart_ice(&ice, ICE_RESTART_LIMIT).unwrap();
    let (outcome, took) = lo.restart_outcome(asked);
    assert_eq!(outcome, IceRestartOutcome::Connected);
    assert!(took < Duration::from_secs(1), "{took:?}");
    settle();
    for n in 65..85 {
        send_sealed(&lo, &mut own, seq(n), n);
    }
    let after = lo.drain();

    // Before the cut and after the restart, each packet as sent: the same SRTP context opened
    // them, its rollover counter carried past the wrap, and the frames opened under the key and
    // replay window the sink had, their counters going on.
    let sent = |range: std::ops::Range<u64>| range.map(|n| (seq(n), 960 * seq(n) as u32, false, opus(1, n))).collect::<Vec<Sent>>();
    fn refs(got: &[ReceivedAudio]) -> Vec<&ReceivedAudio> {
        got.iter().collect()
    }
    assert!(before.iter().chain(&after).all(|p| p.sink == sink));
    assert!(in_order(&refs(&before), &sent(0..20)).unwrap() <= 2);
    assert!(in_order(&refs(&after), &sent(65..85)).unwrap() <= 2);
    assert!(after.iter().all(|p| p.extended_seq > 65_535), "{after:?}");
    let stats = lo.stats(|s| s.sinks[0].packets == (before.len() + after.len()) as u64);
    assert_eq!(stats.sinks[0].decrypt_drops.total(), 0);

    // DTLS never began again.
    let events = lo.close();
    assert!(!events.iter().any(|e| matches!(e, RecvEvent::Connected | RecvEvent::Error { .. })), "{events:?}");
}

#[test]
fn a_restart_with_credentials_the_node_does_not_have_fails_at_its_limit_and_a_right_one_recovers() {
    // The voice timing gives a pair that is never answered up after 3 s, beyond the limit asked for.
    let mut lo = Loopback::open(caps_opus(), false);
    lo.consume(opus_consumer("0", 1111), None);
    lo.connected();
    settle();
    let right = lo.restart_node();
    let wrong = json!({ "usernameFragment": "notthenodes", "password": "notthenodespasswordnotthenodes", "iceLite": true });
    let asked = Instant::now();
    lo.session.restart_ice(&wrong, Duration::from_secs(2)).unwrap();
    let (outcome, took) = lo.restart_outcome(asked);
    assert_eq!(outcome, IceRestartOutcome::Failed { reason: "not connected within 2000 ms".into() });
    assert!(took >= Duration::from_secs(2) && took < Duration::from_millis(2_300), "{took:?}");

    // The session lives on, and the node's credentials bring the path back.
    let asked = Instant::now();
    lo.session.restart_ice(&right, ICE_RESTART_LIMIT).unwrap();
    assert_eq!(lo.restart_outcome(asked).0, IceRestartOutcome::Connected);
    settle();
    for n in 0..10 {
        lo.send(1111, n, 960 * n as u32, false, opus(1, n));
    }
    assert!(lo.drain().len() >= 8);

    // Parameters it cannot use are refused before anything changes.
    assert!(matches!(lo.session.restart_ice(&json!({ "password": "p" }), ICE_RESTART_LIMIT), Err(Error::InvalidParameters(_))));
    assert!(lo.session.restart_ice(&json!({ "usernameFragment": "u", "password": "p", "iceLite": false }), ICE_RESTART_LIMIT).is_err());
    let events = lo.close();
    assert!(!events.iter().any(|e| matches!(e, RecvEvent::Connected | RecvEvent::Error { .. })), "{events:?}");
}

#[test]
fn a_restart_while_connected_is_harmless_and_a_newer_one_supersedes_it() {
    let mut lo = Loopback::open(caps_opus(), false);
    let sink = lo.consume(opus_consumer("0", 1111), None);
    lo.connected();
    settle();
    let sent: Vec<Sent> = (0..90u64).map(|n| (n, 960 * n as u32, false, opus(1, n))).collect();
    let send = |lo: &Loopback, range: std::ops::Range<usize>| {
        for packet in &sent[range] {
            lo.send(1111, packet.0, packet.1, packet.2, packet.3.clone());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    send(&lo, 0..30);
    let ice = lo.restart_node();
    let asked = Instant::now();
    lo.session.restart_ice(&ice, ICE_RESTART_LIMIT).unwrap();
    send(&lo, 30..60);
    assert_eq!(lo.restart_outcome(asked).0, IceRestartOutcome::Connected);

    // The first of two asked back to back is replaced, the second connects.
    let first = lo.restart_node();
    let second = lo.restart_node();
    let asked = Instant::now();
    lo.session.restart_ice(&first, ICE_RESTART_LIMIT).unwrap();
    lo.session.restart_ice(&second, ICE_RESTART_LIMIT).unwrap();
    assert_eq!(lo.restart_outcome(asked).0, IceRestartOutcome::Superseded);
    assert_eq!(lo.restart_outcome(asked).0, IceRestartOutcome::Connected);
    send(&lo, 60..90);

    let got = lo.drain();
    assert!(got.iter().all(|p| p.sink == sink));
    let lost = in_order(&got.iter().collect::<Vec<_>>(), &sent).unwrap();
    assert!(lost <= 3, "{lost} lost");
    let events = lo.close();
    assert!(!events.iter().any(|e| matches!(e, RecvEvent::Connected | RecvEvent::Error { .. })), "{events:?}");
}

fn disconnected(event: &RecvEvent) -> bool {
    *event == RecvEvent::IceState(IceState::Disconnected)
}

#[test]
fn a_dead_path_is_found_dead_within_the_voice_timing() {
    use restart::VOICE_STUN;
    let lo = Loopback::open(caps_opus(), false);
    lo.connected();
    // Past the handshake, cut at some point between two checks.
    std::thread::sleep(Duration::from_millis(1_300));
    lo.path.cut.store(true, Ordering::Relaxed);
    let cut = Instant::now();
    lo.event_within(Duration::from_secs(8), disconnected);
    let took = cut.elapsed();
    eprintln!("found dead {} ms after the cut", took.as_millis());
    // From the first check after the cut, which comes within a keepalive of it.
    let (soonest, latest) = (VOICE_STUN.gives_up_after(), VOICE_STUN.gives_up_after() + VOICE_STUN.keepalive());
    assert!(took + Duration::from_millis(100) >= soonest && took <= latest + Duration::from_millis(300), "{took:?}");
    // Connected and no restart under way: the session leaves the pair given up, for its caller
    // to restart.
    std::thread::sleep(Duration::from_secs(1));
    assert!(!lo.events_so_far().iter().any(|e| matches!(e, RecvEvent::IceState(IceState::Checking))));
    lo.close();
}

#[test]
fn five_percent_loss_each_way_for_30_s_is_never_taken_for_a_dead_path() {
    let mut lo = Loopback::open(caps_opus(), false);
    lo.consume(opus_consumer("0", 1111), None);
    lo.connected();
    settle();
    lo.path.set_loss_percent(5);
    let (start, mut sent) = (Instant::now(), 0u64);
    let mut got = 0;
    while start.elapsed() < Duration::from_secs(30) {
        lo.send(1111, sent, 960 * sent as u32, false, opus(1, sent));
        sent += 1;
        std::thread::sleep(Duration::from_millis(20));
        got += lo.packets.try_iter().count();
    }
    lo.path.set_loss_percent(0);
    got += lo.drain().len();
    let events = lo.close();
    assert!(!events.iter().any(disconnected), "{events:?}");
    // The loss was there: about one packet in twenty never came.
    let lost = sent as usize - got;
    eprintln!("{lost} of {sent} packets lost");
    assert!(lost * 50 > sent as usize && lost * 8 < sent as usize, "{lost} of {sent}");
}

#[test]
fn a_two_second_stall_is_never_taken_for_a_dead_path() {
    let mut lo = Loopback::open(caps_opus(), false);
    lo.consume(opus_consumer("0", 1111), None);
    lo.connected();
    settle();
    // Three stalls, each at another point between two checks.
    for offset in [0, 270, 530] {
        std::thread::sleep(Duration::from_millis(1_000 + offset));
        lo.path.cut.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(2));
        lo.path.cut.store(false, Ordering::Relaxed);
    }
    // A path found dead would be so within 4.4 s of the last stall's start.
    std::thread::sleep(Duration::from_secs(3));
    for n in 0..10 {
        lo.send(1111, n, 960 * n as u32, false, opus(1, n));
    }
    assert!(lo.drain().len() >= 8);
    let events = lo.close();
    assert!(!events.iter().any(disconnected), "{events:?}");
}

#[test]
fn a_restart_while_the_path_is_still_dead_keeps_checking_until_the_path_returns_within_its_limit() {
    let mut lo = Loopback::open(caps_opus(), false);
    lo.consume(opus_consumer("0", 1111), None);
    lo.connected();
    settle();
    lo.path.cut.store(true, Ordering::Relaxed);
    lo.event_within(Duration::from_secs(8), disconnected);
    // The node's signalling does not cross this path: it takes new credentials all the same.
    let ice = lo.restart_node();
    let asked = Instant::now();
    lo.session.restart_ice(&ice, ICE_RESTART_LIMIT).unwrap();
    // Longer than the voice timing takes to give the restarted pair up.
    std::thread::sleep(Duration::from_secs(6));
    lo.path.cut.store(false, Ordering::Relaxed);
    let outcome = lo.event_within(Duration::from_secs(5), |e| matches!(e, RecvEvent::IceRestart(_)));
    let took = asked.elapsed();
    eprintln!("restart connected {} ms after it was asked", took.as_millis());
    assert_eq!(outcome, RecvEvent::IceRestart(IceRestartOutcome::Connected));
    assert!(took >= Duration::from_secs(6) && took < Duration::from_millis(7_500), "{took:?}");
    settle();
    for n in 0..10 {
        lo.send(1111, n, 960 * n as u32, false, opus(1, n));
    }
    assert!(lo.drain().len() >= 8);
    let events = lo.close();
    assert!(!events.iter().any(|e| matches!(e, RecvEvent::Connected | RecvEvent::Error { .. })), "{events:?}");
}

#[test]
fn a_transport_that_never_connected_is_checked_until_its_caller_gives_up() {
    let path = PathFault::default();
    path.cut.store(true, Ordering::Relaxed);
    let lo = Loopback::open_on(caps_opus(), false, path);
    // The voice timing gives the first pair up within some 3 s; the session checks it again.
    lo.event_within(Duration::from_secs(6), disconnected);
    std::thread::sleep(Duration::from_millis(1_500));
    lo.path.cut.store(false, Ordering::Relaxed);
    lo.event_within(Duration::from_secs(4), |e| *e == RecvEvent::Connected);
    lo.close();
}
