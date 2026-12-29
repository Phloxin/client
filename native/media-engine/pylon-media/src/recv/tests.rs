// The receiving session against a stand-in for the node on loopback: a second str0m, ICE-lite and
// the DTLS server, that sends Opus and pictures as the node's consumers do (each consumer's SSRC,
// RTX SSRC and mid, the router's payload types and extension ids, the sender's audio level beside
// them), resends what is NACKed on the RTX stream, and records the feedback it gets back.

use std::{
    collections::HashSet,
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
    /// Makes a video consumer: its mid, SSRC and RTX SSRC.
    ConsumeVideo(String, u32, u32),
    /// Sends one packet of a consumer. The sequence number is the extended one, as SRTP needs it.
    Send { ssrc: u32, seq: u64, timestamp: u32, marker: bool, payload: Vec<u8> },
    /// Sends one packet of a video consumer on payload type `pt`, kept for resending. With `lose`
    /// its first sending is lost on the way; what is resent on the RTX stream is not.
    SendVideo { ssrc: u32, pt: u8, seq: u64, timestamp: u32, marker: bool, payload: Vec<u8>, lose: bool },
    /// Takes new ICE credentials, as the node does for `RestartIce`, and answers with them. Unlike
    /// the node, it no longer takes the old ones.
    RestartIce(Sender<IceCreds>),
}

/// The feedback the stand-in got: NACKs in all, whether transport-wide feedback came, key frame
/// requests in all.
#[derive(Clone, Copy, Debug, Default)]
struct Feedback {
    nacks: u64,
    transport_wide: bool,
    key_frames: u64,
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

/// The stand-in: the router's Opus and audio extensions, with `video` its video codecs (with their
/// RTX) and video extensions too, the receive transport's parameters as the node sends them, and
/// the Opus payload type.
fn stand_in_of(caps: &Value, video: bool) -> (Rtc, UdpSocket, Value, u8) {
    stand_in_stamping(caps, video, true)
}

/// `stand_in_of`, putting a transport-wide sequence number on its audio packets only with
/// `stamp_twcc`: the node puts none on the packets of a consumer that does not take transport-cc.
fn stand_in_stamping(caps: &Value, video: bool, stamp_twcc: bool) -> (Rtc, UdpSocket, Value, u8) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let wire = RecvWire::from_router_capabilities(caps).unwrap();
    let video = video.then(|| RecvVideoWire::from_router_capabilities(caps, &wire));
    let stamped = RecvWire { twcc_id: wire.twcc_id.filter(|_| stamp_twcc), ..wire.clone() };
    let mut exts = extension_map(&stamped, video.as_ref());
    exts.set(audio_level_id(caps), Extension::AudioLevel);
    let mut config = Rtc::builder()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .set_rtp_mode(true)
        .set_ice_lite(true)
        .clear_codecs()
        .set_extension_map(exts)
        .set_stats_interval(Some(Duration::from_millis(200)));
    if video.is_some() {
        // A sender report of the voices within a second, as of the pictures.
        config = config.set_rtcp_report_interval_audio(Duration::from_secs(1));
    }
    add_opus(config.codec_config(), wire.pt);
    if let Some(video) = &video {
        add_video_codecs(config.codec_config(), video);
    }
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

fn stand_in(caps: &Value) -> (Rtc, UdpSocket, Value, u8) {
    stand_in_of(caps, false)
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

/// The SSRC and 16-bit sequence number of an SRTP packet, whose header stays clear; `None` for
/// RTCP and anything else.
fn rtp_ssrc_seq(datagram: &[u8]) -> Option<(u32, u16)> {
    if datagram.len() < 12 || datagram[0] >> 6 != 2 || (192..=223).contains(&datagram[1]) {
        return None;
    }
    Some((u32::from_be_bytes(datagram[8..12].try_into().unwrap()), u16::from_be_bytes([datagram[2], datagram[3]])))
}

/// What the stand-in shares with the test besides its feedback.
#[derive(Default)]
struct StandInTaps {
    /// Packets whose first sending is lost, by SSRC and 16-bit sequence number.
    lose: Mutex<HashSet<(u32, u16)>>,
    /// The SSRC whose packets' sending instants are kept, and those instants by sequence number.
    timed: Mutex<Option<(u32, HashMap<u16, Instant>)>>,
}

#[allow(clippy::too_many_arguments)]
fn run_stand_in(mut rtc: Rtc, socket: UdpSocket, pt: u8, todo: Receiver<Do>, feedback: Arc<Mutex<Feedback>>, path: Arc<PathFault>, taps: Arc<StandInTaps>, stop: Arc<AtomicBool>) {
    let socket = engine::StandInSocket::new(socket);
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
                Do::ConsumeVideo(mid, ssrc, rtx) => {
                    api.declare_media(mid.as_str().into(), MediaKind::Video);
                    api.declare_stream_tx(Ssrc::from(ssrc), Some(Ssrc::from(rtx)), mid.as_str().into(), None);
                }
                Do::Send { ssrc, seq, timestamp, marker, payload } => {
                    let level = level_of(seq);
                    let ext_vals = ExtensionValues { audio_level: Some(level.dbov), voice_activity: Some(level.voice), ..Default::default() };
                    let write = RtpWrite::new(pt.into(), SeqNo::from(seq), timestamp, Instant::now(), payload).marker(marker).nackable(false).ext_vals(ext_vals);
                    api.stream_tx(&Ssrc::from(ssrc)).expect("a consumer of the test").write_rtp(write);
                }
                Do::SendVideo { ssrc, pt, seq, timestamp, marker, payload, lose } => {
                    if lose {
                        taps.lose.lock().unwrap().insert((ssrc, seq as u16));
                    }
                    let write = RtpWrite::new(pt.into(), SeqNo::from(seq), timestamp, Instant::now(), payload).marker(marker).nackable(true);
                    api.stream_tx(&Ssrc::from(ssrc)).expect("a video consumer of the test").write_rtp(write);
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
                    let header = rtp_ssrc_seq(&transmit.contents);
                    if header.is_some_and(|header| taps.lose.lock().unwrap().remove(&header)) || path.drops(&mut lottery) {
                        continue;
                    }
                    let _ = socket.send_to(&transmit.contents, transmit.destination);
                    if let (Some((ssrc, seq)), Some((timed, sent))) = (header, taps.timed.lock().unwrap().as_mut())
                        && ssrc == *timed
                    {
                        sent.insert(seq, Instant::now());
                    }
                }
                Output::Event(RtcEvent::MediaEgressStats(stats)) => {
                    nacks.insert(stats.mid, stats.nacks);
                    feedback.lock().unwrap().nacks = nacks.values().sum();
                }
                Output::Event(RtcEvent::KeyframeRequest(_)) => feedback.lock().unwrap().key_frames += 1,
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
    taps: Arc<StandInTaps>,
    stop: Arc<AtomicBool>,
    node: Option<JoinHandle<()>>,
}

impl Loopback {
    fn open(caps: Value, e2ee: bool) -> Loopback {
        Loopback::open_on(caps, e2ee, false, PathFault::default())
    }

    /// A session that receives pictures, toward a stand-in that sends them.
    fn open_video(caps: Value, e2ee: bool) -> Loopback {
        Loopback::open_on(caps, e2ee, true, PathFault::default())
    }

    /// Opened with the path as `path` has it from the session's first datagram.
    fn open_on(caps: Value, e2ee: bool, video: bool, path: PathFault) -> Loopback {
        Loopback::open_stamping(caps, e2ee, video, path, true)
    }

    /// `open_on`, toward a stand-in that puts transport-wide sequence numbers on its audio packets
    /// only with `stamp_twcc`.
    fn open_stamping(caps: Value, e2ee: bool, video: bool, path: PathFault, stamp_twcc: bool) -> Loopback {
        let (mut rtc, socket, transport, pt) = stand_in_stamping(&caps, video, stamp_twcc);
        let (session, opened, events, packets) = RecvSession::open(RecvParams { router_rtp_capabilities: caps, transport, e2ee, video }).unwrap();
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
        let taps = Arc::new(StandInTaps::default());
        let stop = Arc::new(AtomicBool::new(false));
        let node = {
            let (feedback, path, taps, stop) = (feedback.clone(), path.clone(), taps.clone(), stop.clone());
            std::thread::spawn(move || run_stand_in(rtc, socket, pt, jobs, feedback, path, taps, stop))
        };
        Loopback { session, events, packets, todo, feedback, path, taps, stop, node: Some(node) }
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

    /// A video consumer with these RTP parameters, on the session and on the node.
    fn consume_video(&mut self, rtp: Value, e2ee: Option<SinkE2ee>) -> VideoSinkAdded {
        self.consume_video_with(rtp, e2ee, None)
    }

    /// `consume_video`, with the sink's packets tapped when `tap` is given.
    fn consume_video_with(&mut self, rtp: Value, e2ee: Option<SinkE2ee>, tap: Option<mpsc::SyncSender<TappedPacket>>) -> VideoSinkAdded {
        let encoding = &rtp["encodings"][0];
        let (mid, ssrc, rtx) = (rtp["mid"].as_str().unwrap().to_string(), encoding["ssrc"].as_u64().unwrap() as u32, encoding["rtx"]["ssrc"].as_u64().unwrap() as u32);
        let params = VideoSinkParams { rtp_parameters: rtp, e2ee };
        let sink = match tap {
            None => self.session.add_video_sink(params),
            Some(tap) => self.session.add_video_sink_tapped(params, tap),
        };
        self.todo.send(Do::ConsumeVideo(mid, ssrc, rtx)).unwrap();
        sink.unwrap()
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
    each_sinks_packets_in_arrival_order(false);
}

#[test]
fn in_a_call_that_receives_pictures_each_sinks_packets_come_out_in_arrival_order_with_their_rtp_fields() {
    each_sinks_packets_in_arrival_order(true);
}

fn each_sinks_packets_in_arrival_order(video: bool) {
    let mut lo = Loopback::open_on(caps_opus(), false, video, PathFault::default());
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
    encrypted_packets_through_a_key_change(false);
}

#[test]
fn in_a_call_that_receives_pictures_encrypted_packets_open_through_a_key_change_and_the_rest_are_counted() {
    encrypted_packets_through_a_key_change(true);
}

fn encrypted_packets_through_a_key_change(video: bool) {
    let v1 = pylon_e2ee::Format::from_id(1).unwrap();
    let mut lo = Loopback::open_on(caps_opus(), true, video, PathFault::default());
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
        // The node puts a transport-wide sequence number only on the packets of a consumer that
        // takes transport-cc.
        let mut lo = Loopback::open_stamping(caps_opus(), false, false, PathFault::default(), transport_cc);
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

/// Sends 40 packets of the stand-in's consumer `ssrc`, 5 ms apart, and what the
/// stand-in got back after they all came: whether transport-wide feedback came, and the packets
/// handed out.
fn send_and_look(lo: &Loopback, ssrc: u32) -> (bool, usize) {
    for seq in 1_000..1_040u64 {
        lo.send(ssrc, seq, 960 * seq as u32, false, opus(4, seq));
        std::thread::sleep(Duration::from_millis(5));
    }
    let handed_out = lo.drain().len();
    (lo.feedback().transport_wide, handed_out)
}

#[test]
fn a_call_with_video_acknowledges_what_reaches_its_transport_before_any_sink_is_added() {
    // The node probes the transport's bandwidth as soon as it connects, on an SSRC no sink claims:
    // the packets of a consumer the session has no sink for stand in for those probes here.
    let lo = Loopback::open_video(caps_video(), false);
    lo.connected();
    lo.todo.send(Do::Consume("0".into(), 4444)).unwrap();
    let (feedback, handed_out) = send_and_look(&lo, 4444);
    println!("a call with video, no sink: transport-wide feedback came: {feedback}; packets handed out: {handed_out}");
    assert_eq!((feedback, handed_out), (true, 0));
    lo.close();
}

#[test]
fn a_voice_only_call_acknowledges_only_the_packets_of_its_sinks_from_its_first_sink_as_before() {
    let mut lo = Loopback::open(caps_opus(), false);
    lo.connected();
    // Before any sink: nothing.
    lo.todo.send(Do::Consume("0".into(), 4444)).unwrap();
    let before_sink = send_and_look(&lo, 4444);
    // A sink that takes transport-cc, whose consumer sends nothing yet: the other consumer's
    // packets, which no sink claims, are still not acknowledged.
    let mut rtp = opus_consumer("1", 5555);
    rtp["codecs"][0]["rtcpFeedback"] = json!([{ "type": "transport-cc", "parameter": "" }]);
    lo.consume(rtp, None);
    settle();
    let unclaimed = send_and_look(&lo, 4444);
    // The sink's own packets are.
    let own = send_and_look(&lo, 5555);
    println!("a voice-only call: no sink {before_sink:?}; a sink, packets no sink claims {unclaimed:?}; the sink's own {own:?} (feedback came, packets handed out)");
    assert_eq!(before_sink, (false, 0));
    assert_eq!(unclaimed, (false, 0));
    // UDP on a loaded machine's loopback loses some too.
    assert!(own.0 && own.1 > 30, "{own:?}");
    lo.close();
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
    let open = |caps: Value, transport: Value| RecvSession::open(RecvParams { router_rtp_capabilities: caps, transport, e2ee: false, video: false }).map(|_| ());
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
    let lo = Loopback::open_on(caps_opus(), false, false, path);
    // The voice timing gives the first pair up within some 3 s; the session checks it again.
    lo.event_within(Duration::from_secs(6), disconnected);
    std::thread::sleep(Duration::from_millis(1_500));
    lo.path.cut.store(false, Ordering::Relaxed);
    lo.event_within(Duration::from_secs(4), |e| *e == RecvEvent::Connected);
    lo.close();
}

// Pictures: a sender of the checked-in clips, packetized by the engine's own H264 packetizer and
// sealed as a webcam or a stream, through the stand-in to video sinks.

use crate::{
    h264::{self, PAYLOAD_LIMIT},
    wire::tests::{caps_video, video_consumer},
};
use pylon_e2ee::{Codec, Encryptor};

/// The clip's access units, as the sender seals them.
fn clip(name: &str) -> Vec<Vec<u8>> {
    let data = std::fs::read(format!("{}/testdata/video/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    h264::access_units(&data).into_iter().map(<[u8]>::to_vec).collect()
}

const BASELINE: &str = "h264-constrained-baseline-320x180.h264";
const HIGH: &str = "h264-high-320x180.h264";
const SIZE_CHANGE: &str = "h264-size-change-320x180-to-256x144.h264";

/// The router's payload types of `caps_video`: H264 Baseline and High.
const PT_BASELINE: u8 = 103;
const PT_HIGH: u8 = 105;

/// An access unit as `pylon_e2ee` opens it: every start code four bytes long.
fn opened(unit: &[u8]) -> Vec<u8> {
    h264::nal_units(unit).iter().flat_map(|nal| [0u8, 0, 0, 1].iter().chain(nal.iter()).copied()).collect()
}

/// A sender's frame key, and its sealing of `binding` from counter `counter`.
fn video_key(sender: u64) -> [u8; KEY_LEN] {
    [sender as u8; KEY_LEN]
}

fn sealer_of(sender: u64, counter: u32) -> Encryptor {
    let mut sealer = Encryptor::new(0, counter);
    sealer.set_key(pylon_e2ee::Format::from_id(1).unwrap(), 0, &video_key(sender));
    sealer
}

fn webcam() -> SourceBinding {
    SourceBinding { tag: 2, stream_key: None }
}

fn stream(key: &str) -> SourceBinding {
    SourceBinding { tag: 3, stream_key: Some(key.into()) }
}

/// One video consumer's stream as the node forwards it: its SSRC and payload type, sequence
/// numbers going on across frames, 3000 ticks a frame.
struct VideoStream {
    ssrc: u32,
    pt: u8,
    seq: u64,
    rtp_base: u32,
    frames: u32,
}

/// One packet: sequence number, timestamp, marker, payload.
type VideoPacketSent = (u64, u32, bool, Vec<u8>);

impl VideoStream {
    fn new(ssrc: u32, pt: u8) -> VideoStream {
        // Sequence numbers that wrap during a clip, a timestamp that wraps too.
        VideoStream { ssrc, pt, seq: 65_500, rtp_base: u32::MAX - 30_000, frames: 0 }
    }

    fn rtp_time(&self, frame: u32) -> u32 {
        self.rtp_base.wrapping_add(3000 * frame)
    }

    /// The packets of the next frame, `data` as sealed.
    fn frame(&mut self, data: &[u8]) -> Vec<VideoPacketSent> {
        let payloads = h264::packetize(data, PAYLOAD_LIMIT);
        let (count, rtp_time) = (payloads.len(), self.rtp_time(self.frames));
        self.frames += 1;
        payloads
            .into_iter()
            .enumerate()
            .map(|(n, payload)| {
                self.seq += 1;
                (self.seq - 1, rtp_time, n + 1 == count, payload)
            })
            .collect()
    }
}

impl Loopback {
    fn send_video(&self, stream: &VideoStream, packet: VideoPacketSent, lose: bool) {
        let (seq, timestamp, marker, payload) = packet;
        self.todo.send(Do::SendVideo { ssrc: stream.ssrc, pt: stream.pt, seq, timestamp, marker, payload, lose }).unwrap();
    }

    /// Seals each of `units` and sends it, `pace` apart. The packets sent.
    fn send_units(&self, stream: &mut VideoStream, units: &[Vec<u8>], seal: &mut dyn FnMut(&[u8]) -> Vec<u8>, pace: Duration) -> u64 {
        let mut sent = 0;
        for unit in units {
            for packet in stream.frame(&seal(unit)) {
                self.send_video(stream, packet, false);
                sent += 1;
            }
            std::thread::sleep(pace);
        }
        sent
    }

    /// The first video sink's statistics once `wanted` takes them.
    fn video_stats(&self, wanted: impl Fn(&VideoSinkStats) -> bool) -> VideoSinkStats {
        self.stats(|s| s.video_sinks.first().is_some_and(&wanted)).video_sinks[0].clone()
    }
}

/// Takes a video sink's pictures on a thread of its own as they come, as a decoder would.
struct Collector {
    got: Arc<Mutex<Vec<ReceivedFrame>>>,
}

impl Collector {
    fn new(frames: Receiver<ReceivedFrame>) -> Collector {
        let got = Arc::new(Mutex::new(Vec::new()));
        let into = got.clone();
        // Until the sink's channel ends.
        std::thread::spawn(move || {
            for frame in frames.iter() {
                into.lock().unwrap().push(frame);
            }
        });
        Collector { got }
    }

    /// The pictures taken by when none came for `quiet`.
    fn quiet(&self, quiet: Duration) -> Vec<ReceivedFrame> {
        let mut seen = usize::MAX;
        loop {
            let count = self.got.lock().unwrap().len();
            if count == seen {
                return std::mem::take(&mut *self.got.lock().unwrap());
            }
            seen = count;
            std::thread::sleep(quiet);
        }
    }

    /// The pictures taken by when none came for 700 ms: past a repair window of a loopback
    /// session, whose round trip str0m takes as unknown.
    fn pictures(&self) -> Vec<ReceivedFrame> {
        self.quiet(Duration::from_millis(700))
    }
}

/// The indices of `units` `got` are, in order, checked as opened exactly: each picture its unit,
/// key where the clip has its key frames (every 30th), one layer, at its own timestamp.
fn which(got: &[ReceivedFrame], units: &[Vec<u8>], stream: &VideoStream, codec: RecvCodec) -> Vec<usize> {
    let mut at = 0;
    let mut indices = Vec::new();
    for frame in got {
        let Some(offset) = units[at..].iter().position(|unit| opened(unit) == frame.data) else {
            panic!("{frame:?} is not a unit after {at}");
        };
        let n = at + offset;
        assert_eq!((frame.codec, frame.key, frame.rtp_time), (codec, n % 30 == 0, stream.rtp_time(n as u32)), "picture {n}");
        assert_eq!(frame.layers, vec![LayerSpan { spatial: 0, range: 0..frame.data.len() }]);
        assert!(frame.complete >= frame.arrival);
        indices.push(n);
        at = n + 1;
    }
    indices
}

#[test]
fn every_picture_of_a_clip_arrives_opened_in_order_as_it_was_sealed_as_a_webcam_and_as_a_stream() {
    for (name, pt, codec, binding) in [(BASELINE, PT_BASELINE, RecvCodec::H264, webcam()), (HIGH, PT_HIGH, RecvCodec::H264High, stream("9:3:share"))] {
        let mut lo = Loopback::open_video(caps_video(), true);
        let sink = lo.consume_video(video_consumer(pt, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: binding.clone() }));
        assert_eq!((sink.codec, sink.spatial_layers), (codec, 1));
        lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
        lo.connected();
        settle();
        let id = sink.id;
        let collector = Collector::new(sink.frames);
        let (units, source) = (clip(name), binding.to_source().unwrap());
        let mut sealer = sealer_of(21, 0);
        let mut stream = VideoStream::new(5000, pt);
        let sent = lo.send_units(&mut stream, &units, &mut |unit| sealer.encrypt(Codec::H264, &source, unit).unwrap(), Duration::from_millis(15));
        let got = collector.pictures();
        assert!(got.iter().all(|f| f.sink == id));
        assert_eq!(which(&got, &units, &stream, codec), (0..60).collect::<Vec<_>>(), "{name}");
        let stats = lo.video_stats(|v| v.frames_received == 60 && v.packets == sent);
        assert_eq!(
            (stats.sink, stats.codec, stats.key_frames, stats.packets_lost, stats.frames_dropped_incomplete, stats.frames_dropped_behind, stats.failed),
            (id, codec, 2, 0, 0, 0, None)
        );
        assert_eq!(stats.decrypt_drops, DecryptDrops::default());
        let events = lo.close();
        assert!(!events.iter().any(|e| matches!(e, RecvEvent::Error { .. } | RecvEvent::VideoSinkFailed { .. })), "{events:?}");
    }
}

#[test]
fn a_size_change_in_the_middle_of_a_stream_passes_through() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_HIGH, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: stream("s") }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = clip(SIZE_CHANGE);
    let mut sealer = sealer_of(21, 0);
    let source = stream("s").to_source().unwrap();
    let mut video = VideoStream::new(5000, PT_HIGH);
    lo.send_units(&mut video, &units, &mut |unit| sealer.encrypt(Codec::H264, &source, unit).unwrap(), Duration::from_millis(15));
    let got = collector.pictures();
    assert_eq!(which(&got, &units, &video, RecvCodec::H264High), (0..60).collect::<Vec<_>>());
    // The second half's key picture carries its own parameter sets: an SPS other than the first's.
    let sps = |frame: &ReceivedFrame| h264::nal_units(&frame.data).into_iter().find(|nal| h264::nal_type(nal) == 7).map(<[u8]>::to_vec);
    assert_ne!(sps(&got[0]), sps(&got[30]));
    lo.close();
}

#[test]
fn reordered_packets_are_put_back_in_order() {
    let mut lo = Loopback::open_video(caps_video(), false);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), None);
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = &clip(BASELINE)[..20];
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let packets: Vec<VideoPacketSent> = units.iter().flat_map(|unit| stream.frame(unit)).collect();
    // Every other pair swapped, and one packet in seven sent five places later: packets of a frame
    // among each other and across frames. The first stays first: str0m takes a stream's first
    // packet for its start and drops an older one that comes after it.
    let mut order: Vec<usize> = (0..packets.len()).collect();
    for pair in order.chunks_mut(4).skip(1) {
        pair.swap(0, 1);
    }
    for at in (3..order.len().saturating_sub(6)).step_by(7) {
        let moved = order.remove(at);
        order.insert(at + 5, moved);
    }
    assert_ne!(order, (0..packets.len()).collect::<Vec<_>>());
    for (n, at) in order.into_iter().enumerate() {
        lo.send_video(&stream, packets[at].clone(), false);
        if n % 4 == 3 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let got = collector.pictures();
    assert_eq!(which(&got, units, &stream, RecvCodec::H264), (0..20).collect::<Vec<_>>());
    let stats = lo.video_stats(|v| v.frames_received == 20);
    assert_eq!((stats.packets, stats.packets_lost, stats.frames_dropped_behind), (packets.len() as u64, 0, 0));
    lo.close();
}

#[test]
fn lost_packets_are_repaired_by_nack_and_rtx() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = clip(BASELINE);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let mut lost = 0;
    for (n, unit) in units.iter().enumerate() {
        let sealed = sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap();
        for (k, packet) in stream.frame(&sealed).into_iter().enumerate() {
            // The first packet of every seventh frame, and one in the middle of a key frame, each lost
            // on its first way. Not in the last frame: a loss is found by the packets after it.
            let lose = (n % 7 == 3 && k == 0 && n + 1 < units.len()) || (n == 30 && k == 2);
            lost += u64::from(lose);
            lo.send_video(&stream, packet, lose);
        }
        // Slower than a repair, so few pictures wait behind one.
        std::thread::sleep(Duration::from_millis(25));
    }
    let got = collector.pictures();
    assert_eq!(which(&got, &units, &stream, RecvCodec::H264), (0..60).collect::<Vec<_>>());
    assert!(lost >= 9, "{lost}");
    let stats = lo.video_stats(|v| v.frames_received == 60 && v.nacks > 0);
    assert_eq!((stats.packets_lost, stats.frames_dropped_incomplete, stats.frames_dropped_behind, stats.plis), (0, 0, 0, 0));
    assert!(lo.feedback().nacks > 0);
    lo.close();
}

#[test]
fn a_loss_not_repaired_is_given_up_asks_for_a_key_frame_and_only_a_key_picture_comes_after() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = clip(BASELINE);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let pace = Duration::from_millis(10);
    for (n, unit) in units[..30].iter().enumerate() {
        let sealed = sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap();
        for (k, packet) in stream.frame(&sealed).into_iter().enumerate() {
            // Frame 5's first packet never sent at all: the node has nothing to resend.
            if !(n == 5 && k == 0) {
                lo.send_video(&stream, packet, false);
            }
        }
        std::thread::sleep(pace);
    }
    // Past the repair window: the frames after the gap are given up to before the key frame
    // comes, so the pictures after it do not come all at once.
    std::thread::sleep(Duration::from_millis(700));
    assert!(lo.feedback().key_frames >= 1, "{:?}", lo.feedback());
    lo.send_units(&mut stream, &units[30..], &mut |unit| sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap(), pace);
    let got = collector.pictures();
    assert_eq!(which(&got, &units, &stream, RecvCodec::H264), [(0..5).collect::<Vec<_>>(), (30..60).collect()].concat());
    let stats = lo.video_stats(|v| v.frames_received == 35 && v.plis > 0);
    // The picture the gap was in, and the 24 that came before the key frame.
    assert_eq!((stats.packets_lost, stats.frames_dropped_incomplete, stats.frames_dropped_behind), (1, 25, 0));
    lo.close();
}

#[test]
fn after_a_loss_an_idr_picture_sent_without_its_parameter_sets_opens_with_the_remembered_ones_in_front() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = clip(BASELINE);
    // The second key picture as a sender that sends its sets only once sends it.
    let bare: Vec<u8> = h264::nal_units(&units[30]).into_iter().filter(|nal| !matches!(h264::nal_type(nal), 7 | 8)).flat_map(|nal| [0u8, 0, 0, 1].iter().chain(nal).copied()).collect();
    assert!(bare.len() < opened(&units[30]).len());
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    for (n, unit) in units.iter().enumerate() {
        let sealed = sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), if n == 30 { &bare } else { unit }).unwrap();
        for (k, packet) in stream.frame(&sealed).into_iter().enumerate() {
            // Frame 25's first packet never sent at all: the node has nothing to resend.
            if !(n == 25 && k == 0) {
                lo.send_video(&stream, packet, false);
            }
        }
        // Past the repair window before the key picture: at these 100 pictures a second more would
        // wait behind the gap than a sink's queue and backlog take (sized for 60 a second), and all
        // would come at once when it is given up: the last one is then dropped as behind unless the
        // collector's thread runs in the middle of that, which on a loaded machine it does not.
        std::thread::sleep(Duration::from_millis(if n == 29 { 700 } else { 10 }));
    }
    // Picture 30 handed out as the sender's whole access unit was, its sets in front.
    let got = collector.pictures();
    assert_eq!(which(&got, &units, &stream, RecvCodec::H264), [(0..25).collect::<Vec<_>>(), (30..60).collect()].concat());
    let stats = lo.video_stats(|v| v.frames_received == 55);
    assert_eq!((stats.packets_lost, stats.key_frames, stats.frames_dropped_behind), (1, 2, 0));
    lo.close();
}

/// The tap's copies until none came for 700 ms: (stage, sequence number, timestamp, marker,
/// payload).
fn tapped(tap: &mpsc::Receiver<TappedPacket>) -> Vec<(TapStage, u64, u32, bool, Vec<u8>)> {
    let mut got = Vec::new();
    while let Ok(packet) = tap.recv_timeout(Duration::from_millis(700)) {
        got.push((packet.stage, packet.seq, packet.rtp_time, packet.marker, packet.payload.to_vec()));
    }
    got
}

/// The router's VP9 payload type in `caps_video`.
const PT_VP9: u8 = 107;

#[test]
fn a_tapped_vp9_sink_yields_its_packets_as_they_came_and_in_order_with_its_gaps_and_its_pictures() {
    let mut lo = Loopback::open_video(caps_video(), false);
    // Taken untapped as well: VP9 is received like any other codec.
    let (tap, copies) = mpsc::sync_channel(1024);
    let sink = lo.consume_video_with(video_consumer(PT_VP9, "4", 5000, 5001), None, Some(tap));
    assert_eq!(sink.codec, RecvCodec::Vp9);
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let stream = VideoStream::new(5000, PT_VP9);
    // Nine packets of three layer frames, one each of three pictures, as VP9 packets: 3 sent after
    // 4, and 6 never sent. The first picture is a key picture, the others predicted from it.
    let packet = |n: u64| {
        let (b, e) = (n.is_multiple_of(3), n % 3 == 2);
        let flags = if n < 3 { 0 } else { 0x40 } | if b { 0x08 } else { 0 } | if e { 0x04 } else { 0 };
        (65_500 + n, 3000 * (n as u32 / 3), e, [&[flags][..], &[n as u8; 40]].concat())
    };
    for n in [0, 1, 2, 4, 3, 5, 7, 8] {
        lo.send_video(&stream, packet(n), false);
    }
    let got = tapped(&copies);
    let stage = |wanted: fn(&TapStage) -> bool| got.iter().filter(|p| wanted(&p.0)).map(|p| (p.1, p.2, p.3, p.4.clone())).collect::<Vec<_>>();
    let packets = |ns: &[u64]| ns.iter().map(|&n| packet(n)).collect::<Vec<_>>();
    assert_eq!(stage(|s| *s == TapStage::Arrived), packets(&[0, 1, 2, 4, 3, 5, 7, 8]));
    assert_eq!(stage(|s| *s == TapStage::Ordered), packets(&[0, 1, 2, 3, 4, 5, 7, 8]));
    // The gap in its place among the ordered copies, naming the packet missing.
    let ordered: Vec<(TapStage, u64)> = got.iter().filter(|p| p.0 != TapStage::Arrived).map(|p| (p.0, p.1)).collect();
    assert_eq!(ordered[6], (TapStage::Gap { lost: 1 }, 65_506));
    assert_eq!(ordered.len(), 9);
    // The two pictures before the gap, whole; the third has lost its start.
    let pictures = collector.pictures();
    assert_eq!(pictures.iter().map(|f| (f.rtp_time, f.key, f.data.len())).collect::<Vec<_>>(), vec![(0, true, 120), (3000, false, 120)]);
    assert_eq!(pictures[0].data, [vec![0u8; 40], vec![1; 40], vec![2; 40]].concat());
    let stats = lo.video_stats(|v| v.packets == 8 && v.packets_lost == 1);
    assert_eq!((stats.codec, stats.frames_received, stats.failed), (RecvCodec::Vp9, 2, None));
    lo.close();
}

#[test]
fn a_tapped_h264_sink_yields_its_packets_and_its_pictures() {
    let mut lo = Loopback::open_video(caps_video(), false);
    let (tap, copies) = mpsc::sync_channel(4096);
    let sink = lo.consume_video_with(video_consumer(PT_BASELINE, "4", 5000, 5001), None, Some(tap));
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = &clip(BASELINE)[..10];
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let sent = lo.send_units(&mut stream, units, &mut |unit| unit.to_vec(), Duration::from_millis(10));
    assert_eq!(which(&collector.pictures(), units, &stream, RecvCodec::H264), (0..10).collect::<Vec<_>>());
    let got = tapped(&copies);
    for stage in [TapStage::Arrived, TapStage::Ordered] {
        let seqs: Vec<u64> = got.iter().filter(|p| p.0 == stage).map(|p| p.1).collect();
        assert_eq!(seqs, (65_500..65_500 + sent).collect::<Vec<_>>(), "{stage:?}");
    }
    lo.close();
}

#[test]
fn the_tap_admits_no_codec_the_session_did_not_take_and_keeps_the_other_refusals() {
    let mut lo = Loopback::open_video(caps_video(), false);
    let (tap, _copies) = mpsc::sync_channel(16);
    let mut h265 = video_consumer(PT_VP9, "4", 5000, 5001);
    h265["codecs"][0]["mimeType"] = json!("video/H265");
    let mut no_rtx = video_consumer(PT_VP9, "5", 6000, 6001);
    no_rtx["encodings"][0].as_object_mut().unwrap().remove("rtx");
    for (rtp, why) in [(h265, "H265"), (no_rtx, "no RTX")] {
        let refused = lo.session.add_video_sink_tapped(VideoSinkParams { rtp_parameters: rtp, e2ee: None }, tap.clone()).unwrap_err();
        assert!(refused.to_string().contains(why), "{refused}");
    }
    lo.close();
}

// Pictures of VP9 and AV1: the checked-in clips (and layered pictures made here) sealed as the
// sender seals them, packetized by a sender's packetizer, through the stand-in to video sinks.

use crate::{
    av1,
    recv::video::{av1::sealed_form, vp9::testing as vp9_testing},
};

const PT_AV1: u8 = 101;

/// The VP9 clip's frames, and whether each is a key frame.
fn vp9_clip() -> Vec<(Vec<u8>, bool)> {
    vp9_testing::ivf_frames(&std::fs::read(format!("{}/testdata/video/vp9-profile0-320x180.ivf", env!("CARGO_MANIFEST_DIR"))).unwrap())
}

/// The AV1 clip's temporal units.
fn av1_clip() -> Vec<Vec<u8>> {
    let data = std::fs::read(format!("{}/testdata/video/av1-profile0-320x180.ivf", env!("CARGO_MANIFEST_DIR"))).unwrap();
    av1::ivf_frames(&data).unwrap().into_iter().map(<[u8]>::to_vec).collect()
}

/// The bytes of layer `spatial` of picture `n` of a layered stream made here.
fn layer_bytes(n: u32, spatial: u8) -> Vec<u8> {
    let len = 1300 + 900 * usize::from(spatial) + 7 * n as usize;
    (0..len).map(|i| (i as u32).wrapping_mul(13).wrapping_add(n * 5 + u32::from(spatial)) as u8).collect()
}

impl VideoStream {
    /// The packets of the next picture, from the payloads of each of its layer frames: all at one
    /// timestamp, the marker on the last packet of the last layer.
    fn picture(&mut self, layers: &[Vec<Vec<u8>>]) -> Vec<VideoPacketSent> {
        let rtp_time = self.rtp_time(self.frames);
        self.frames += 1;
        let payloads: Vec<&Vec<u8>> = layers.iter().flatten().collect();
        let count = payloads.len();
        payloads
            .into_iter()
            .enumerate()
            .map(|(n, payload)| {
                self.seq += 1;
                (self.seq - 1, rtp_time, n + 1 == count, payload.clone())
            })
            .collect()
    }
}

/// A VP9 picture's packets: each of `layers` (spatial layer, sealed layer frame) packetized with
/// the descriptors Chromium's webcam sends.
fn vp9_picture(stream: &mut VideoStream, picture: u16, key: bool, layers: &[(u8, Vec<u8>)]) -> Vec<VideoPacketSent> {
    let payloads: Vec<Vec<Vec<u8>>> =
        layers.iter().map(|(spatial, sealed)| vp9_testing::packetize(sealed, &vp9_testing::Layout::chromium(picture, *spatial, 0, key, key && *spatial == 0), PAYLOAD_LIMIT)).collect();
    stream.picture(&payloads)
}

/// The indices of `expected` the pictures in `got` are, in order: each picture exactly its
/// entry, key as `keys` says, at its own timestamp, its layers as `spatial` says.
fn pictures_are(got: &[ReceivedFrame], expected: &[Vec<u8>], keys: &[bool], spatial: &[u8], stream: &VideoStream, codec: RecvCodec) -> Vec<usize> {
    let mut at = 0;
    let mut indices = Vec::new();
    for frame in got {
        let Some(offset) = expected[at..].iter().position(|data| *data == frame.data) else {
            panic!("{frame:?} is not a picture after {at}");
        };
        let n = at + offset;
        assert_eq!((frame.codec, frame.key, frame.rtp_time), (codec, keys[n], stream.rtp_time(n as u32)), "picture {n}");
        assert_eq!(frame.layers.iter().map(|l| l.spatial).collect::<Vec<_>>(), spatial);
        assert_eq!(frame.layers.last().unwrap().range.end, frame.data.len());
        assert!(frame.complete >= frame.arrival);
        indices.push(n);
        at = n + 1;
    }
    indices
}

#[test]
fn every_picture_of_the_vp9_clip_arrives_opened_in_order_as_it_was_sealed_as_a_webcam() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_VP9, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    assert_eq!((sink.codec, sink.spatial_layers), (RecvCodec::Vp9, 1));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let id = sink.id;
    let collector = Collector::new(sink.frames);
    let clip = vp9_clip();
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_VP9);
    let mut sent = 0;
    for (n, (frame, key)) in clip.iter().enumerate() {
        let sealed = sealer.encrypt(Codec::Vp9, &pylon_e2ee::Source::webcam(), frame).unwrap();
        for packet in vp9_picture(&mut stream, n as u16, *key, &[(0, sealed)]) {
            lo.send_video(&stream, packet, false);
            sent += 1;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let got = collector.pictures();
    assert!(got.iter().all(|f| f.sink == id));
    let frames: Vec<Vec<u8>> = clip.iter().map(|(frame, _)| frame.clone()).collect();
    let keys: Vec<bool> = clip.iter().map(|(_, key)| *key).collect();
    assert_eq!(keys.iter().filter(|k| **k).count(), 2);
    assert_eq!(pictures_are(&got, &frames, &keys, &[0], &stream, RecvCodec::Vp9), (0..60).collect::<Vec<_>>());
    let stats = lo.video_stats(|v| v.frames_received == 60 && v.packets == sent);
    assert_eq!((stats.codec, stats.key_frames, stats.packets_lost, stats.frames_dropped_incomplete, stats.frames_dropped_behind, stats.failed), (RecvCodec::Vp9, 2, 0, 0, 0, None));
    assert_eq!(stats.decrypt_drops, DecryptDrops::default());
    let events = lo.close();
    assert!(!events.iter().any(|e| matches!(e, RecvEvent::Error { .. } | RecvEvent::VideoSinkFailed { .. })), "{events:?}");
}

/// A consumer of a layered VP9 webcam, as the node describes it.
fn layered_vp9_consumer(mid: &str, ssrc: u32) -> Value {
    let mut rtp = video_consumer(PT_VP9, mid, ssrc, ssrc + 1);
    rtp["encodings"][0]["scalabilityMode"] = json!("L3T3_KEY");
    rtp
}

/// The sealed layer frames of picture `n` of a layered stream made here.
fn sealed_layers(sealer: &mut Encryptor, n: u32, layers: &[u8]) -> Vec<(u8, Vec<u8>)> {
    layers.iter().map(|s| (*s, sealer.encrypt(Codec::Vp9, &pylon_e2ee::Source::webcam(), &layer_bytes(n, *s)).unwrap())).collect()
}

#[test]
fn pictures_of_three_layers_each_sealed_on_its_own_arrive_whole_with_every_layer_opened() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(layered_vp9_consumer("4", 5000), Some(SinkE2ee { sender: 21, source: webcam() }));
    assert_eq!((sink.codec, sink.spatial_layers), (RecvCodec::Vp9, 3));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_VP9);
    // Key pictures at 0 and 12 with all three layers, as the node forwards one; between them the
    // top layer alone, and for a while all three again.
    let layers_of = |n: u32| -> Vec<u8> {
        match n {
            0 | 12 => vec![0, 1, 2],
            6..=9 => vec![0, 1, 2],
            _ => vec![2],
        }
    };
    let mut expected = Vec::new();
    for n in 0..20 {
        let layers = sealed_layers(&mut sealer, n, &layers_of(n));
        expected.push(layers_of(n).iter().flat_map(|s| layer_bytes(n, *s)).collect::<Vec<u8>>());
        for packet in vp9_picture(&mut stream, n as u16, n == 0 || n == 12, &layers) {
            lo.send_video(&stream, packet, false);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let got = collector.pictures();
    assert_eq!(got.len(), 20);
    for (n, frame) in got.iter().enumerate() {
        assert_eq!((frame.key, frame.rtp_time, &frame.data), (n == 0 || n == 12, stream.rtp_time(n as u32), &expected[n]), "picture {n}");
        // The layers in order, each its own span of the opened bytes.
        let spans: Vec<(u8, usize)> = frame.layers.iter().map(|l| (l.spatial, l.range.len())).collect();
        let wanted: Vec<(u8, usize)> = layers_of(n as u32).iter().map(|s| (*s, layer_bytes(n as u32, *s).len())).collect();
        assert_eq!(spans, wanted, "picture {n}");
    }
    let stats = lo.video_stats(|v| v.frames_received == 20);
    assert_eq!((stats.key_frames, stats.packets_lost, stats.frames_dropped_incomplete, stats.failed), (2, 0, 0, None));
    assert_eq!(stats.decrypt_drops, DecryptDrops::default());
    lo.close();
}

#[test]
fn a_vp9_loss_in_the_middle_of_a_layer_frame_drops_that_picture_and_the_next_key_picture_is_the_next_delivered() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(layered_vp9_consumer("4", 5000), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_VP9);
    let pace = Duration::from_millis(10);
    let mut send = |lo: &Loopback, stream: &mut VideoStream, n: u32, lose: Option<(usize, usize)>| {
        let key = n.is_multiple_of(10);
        let layers = sealed_layers(&mut sealer, n, if key { &[0, 1, 2] } else { &[2] });
        let payloads: Vec<Vec<Vec<u8>>> =
            layers.iter().map(|(s, sealed)| vp9_testing::packetize(sealed, &vp9_testing::Layout::chromium(n as u16, *s, 0, key, key && *s == 0), PAYLOAD_LIMIT)).collect();
        let packets = stream.picture(&payloads);
        // `lose` is the layer frame and the packet in it that never reach the session.
        let at = lose.map(|(layer, packet)| payloads[..layer].iter().map(Vec::len).sum::<usize>() + packet);
        assert!(lose.is_none_or(|(layer, packet)| payloads[layer].len() > packet + 1), "a packet in the middle of the layer frame");
        for (k, packet) in packets.into_iter().enumerate() {
            if Some(k) != at {
                lo.send_video(stream, packet, false);
            }
        }
        std::thread::sleep(pace);
    };
    // Picture 5 loses a packet in the middle of its only layer frame, picture 10 (a key picture)
    // loses one in the middle of its second layer frame; neither is ever sent.
    for n in 0..10 {
        send(&lo, &mut stream, n, (n == 5).then_some((0, 1)));
    }
    // Past the repair window: the pictures after the gap are given up to before the next key
    // picture comes, as the session asks for one.
    std::thread::sleep(Duration::from_millis(700));
    assert!(lo.feedback().key_frames >= 1, "{:?}", lo.feedback());
    for n in 10..20 {
        send(&lo, &mut stream, n, (n == 10).then_some((1, 1)));
    }
    std::thread::sleep(Duration::from_millis(700));
    for n in 20..30 {
        send(&lo, &mut stream, n, None);
    }
    let got = collector.pictures();
    // Before the first loss, then nothing until the key picture at 20 (picture 10 lost a layer
    // frame's packet: its other layer frames came and opened but must not pass for a key
    // picture), and everything from it.
    let rtp_times: Vec<u32> = got.iter().map(|f| f.rtp_time).collect();
    let expected: Vec<u32> = (0..5).chain(20..30).map(|n| stream.rtp_time(n)).collect();
    assert_eq!(rtp_times, expected);
    assert_eq!(got.iter().filter(|f| f.key).map(|f| f.layers.len()).collect::<Vec<_>>(), vec![3, 3]);
    let stats = lo.video_stats(|v| v.frames_received == 15);
    assert_eq!((stats.packets_lost, stats.key_frames, stats.failed), (2, 2, None));
    assert_eq!(stats.decrypt_drops, DecryptDrops::default());
    lo.close();
}

#[test]
fn every_picture_of_the_av1_clip_arrives_opened_in_order_as_it_was_sealed_as_a_stream() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let binding = stream("9:3:share");
    let sink = lo.consume_video(video_consumer(PT_AV1, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: binding.clone() }));
    assert_eq!((sink.codec, sink.spatial_layers), (RecvCodec::Av1, 1));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let id = sink.id;
    let collector = Collector::new(sink.frames);
    let (units, source) = (av1_clip(), binding.to_source().unwrap());
    let mut sealer = sealer_of(21, 0);
    let mut video = VideoStream::new(5000, PT_AV1);
    let mut sent = 0;
    for unit in &units {
        // As the engine does it: the unit sealed, then packetized with N on a new sequence.
        let sealed = sealer.encrypt(Codec::Av1, &source, unit).unwrap();
        for packet in video.picture(&[av1::packetize(&sealed, av1::has_sequence_header(unit), PAYLOAD_LIMIT).unwrap()]) {
            lo.send_video(&video, packet, false);
            sent += 1;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let got = collector.pictures();
    assert!(got.iter().all(|f| f.sink == id));
    let opened: Vec<Vec<u8>> = units.iter().map(|unit| sealed_form(unit)).collect();
    let keys: Vec<bool> = (0..60).map(|n| n % 30 == 0).collect();
    assert_eq!(pictures_are(&got, &opened, &keys, &[0], &video, RecvCodec::Av1), (0..60).collect::<Vec<_>>());
    let stats = lo.video_stats(|v| v.frames_received == 60 && v.packets == sent);
    assert_eq!((stats.codec, stats.key_frames, stats.packets_lost, stats.frames_dropped_incomplete, stats.failed), (RecvCodec::Av1, 2, 0, 0, None));
    assert_eq!(stats.decrypt_drops, DecryptDrops::default());
    let events = lo.close();
    assert!(!events.iter().any(|e| matches!(e, RecvEvent::Error { .. } | RecvEvent::VideoSinkFailed { .. })), "{events:?}");
}

#[test]
fn an_av1_loss_in_the_middle_of_a_unit_drops_that_picture_and_the_next_key_picture_is_the_next_delivered() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_AV1, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = av1_clip();
    let mut sealer = sealer_of(21, 0);
    let mut video = VideoStream::new(5000, PT_AV1);
    let pace = Duration::from_millis(10);
    // Packets small enough for a unit to take several; one before the next key picture loses its
    // middle packet, which never comes.
    let sealed: Vec<Vec<u8>> = units.iter().map(|unit| sealer.encrypt(Codec::Av1, &pylon_e2ee::Source::webcam(), unit).unwrap()).collect();
    let packets: Vec<Vec<Vec<u8>>> = sealed.iter().zip(&units).map(|(s, unit)| av1::packetize(s, av1::has_sequence_header(unit), 120).unwrap()).collect();
    let lost_unit = (1..30).find(|n| packets[*n].len() >= 3).expect("a unit of three packets or more before the key picture at 30");
    for (n, payloads) in packets[..30].iter().enumerate() {
        for (k, packet) in video.picture(std::slice::from_ref(payloads)).into_iter().enumerate() {
            if !(n == lost_unit && k == 1) {
                lo.send_video(&video, packet, false);
            }
        }
        std::thread::sleep(pace);
    }
    std::thread::sleep(Duration::from_millis(700));
    assert!(lo.feedback().key_frames >= 1, "{:?}", lo.feedback());
    for payloads in &packets[30..] {
        for packet in video.picture(std::slice::from_ref(payloads)) {
            lo.send_video(&video, packet, false);
        }
        std::thread::sleep(pace);
    }
    let got = collector.pictures();
    let opened: Vec<Vec<u8>> = units.iter().map(|unit| sealed_form(unit)).collect();
    let keys: Vec<bool> = (0..60).map(|n| n % 30 == 0).collect();
    assert_eq!(pictures_are(&got, &opened, &keys, &[0], &video, RecvCodec::Av1), [(0..lost_unit).collect::<Vec<_>>(), (30..60).collect()].concat());
    let stats = lo.video_stats(|v| v.frames_received == (lost_unit + 30) as u64);
    assert_eq!((stats.packets_lost, stats.key_frames, stats.failed), (1, 2, None));
    assert_eq!(stats.decrypt_drops, DecryptDrops::default());
    lo.close();
}

#[test]
fn pictures_sealed_with_another_key_open_nothing_in_vp9_or_av1() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let vp9 = lo.consume_video(video_consumer(PT_VP9, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    let av1_sink = lo.consume_video(video_consumer(PT_AV1, "5", 6000, 6001), Some(SinkE2ee { sender: 22, source: webcam() }));
    lo.session.set_key(21, 1, 0, [99; KEY_LEN]).unwrap();
    lo.session.set_key(22, 1, 0, [98; KEY_LEN]).unwrap();
    lo.connected();
    settle();
    let (first, second) = (Collector::new(vp9.frames), Collector::new(av1_sink.frames));
    let (mut sealer_21, mut sealer_22) = (sealer_of(21, 0), sealer_of(22, 0));
    let (mut vp9_stream, mut av1_stream) = (VideoStream::new(5000, PT_VP9), VideoStream::new(6000, PT_AV1));
    let (vp9_frames, av1_units) = (vp9_clip(), av1_clip());
    for n in 0..10 {
        let (frame, key) = &vp9_frames[n];
        let sealed = sealer_21.encrypt(Codec::Vp9, &pylon_e2ee::Source::webcam(), frame).unwrap();
        for packet in vp9_picture(&mut vp9_stream, n as u16, *key, &[(0, sealed)]) {
            lo.send_video(&vp9_stream, packet, false);
        }
        let unit = &av1_units[n];
        let sealed = sealer_22.encrypt(Codec::Av1, &pylon_e2ee::Source::webcam(), unit).unwrap();
        for packet in av1_stream.picture(&[av1::packetize(&sealed, av1::has_sequence_header(unit), PAYLOAD_LIMIT).unwrap()]) {
            lo.send_video(&av1_stream, packet, false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(first.pictures().is_empty() && second.pictures().is_empty());
    let stats = lo.stats(|s| s.video_sinks.len() == 2 && s.video_sinks.iter().all(|v| v.decrypt_drops.auth == 10)).video_sinks;
    assert_eq!(stats.iter().map(|v| (v.codec, v.frames_received, v.key_frames)).collect::<Vec<_>>(), vec![(RecvCodec::Vp9, 0, 0), (RecvCodec::Av1, 0, 0)]);
    lo.close();
}

#[test]
fn pictures_that_do_not_open_are_counted_and_none_is_handed_out() {
    let mut lo = Loopback::open_video(caps_video(), true);
    // Sender 21's key is not the one its frames are sealed with; sender 22's webcam sink takes its
    // stream's frames.
    let wrong_key = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    let wrong_binding = lo.consume_video(video_consumer(PT_BASELINE, "5", 6000, 6001), Some(SinkE2ee { sender: 22, source: webcam() }));
    lo.session.set_key(21, 1, 0, [99; KEY_LEN]).unwrap();
    lo.session.set_key(22, 1, 0, video_key(22)).unwrap();
    lo.connected();
    settle();
    let (first, second) = (Collector::new(wrong_key.frames), Collector::new(wrong_binding.frames));
    let units = &clip(BASELINE)[..10];
    let (mut sealer_21, mut sealer_22) = (sealer_of(21, 0), sealer_of(22, 0));
    let (mut stream_21, mut stream_22) = (VideoStream::new(5000, PT_BASELINE), VideoStream::new(6000, PT_BASELINE));
    let share = stream("22:1:share").to_source().unwrap();
    for unit in units {
        for packet in stream_21.frame(&sealer_21.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap()) {
            lo.send_video(&stream_21, packet, false);
        }
        for packet in stream_22.frame(&sealer_22.encrypt(Codec::H264, &share, unit).unwrap()) {
            lo.send_video(&stream_22, packet, false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(first.pictures().is_empty() && second.pictures().is_empty());
    let stats = lo.stats(|s| s.video_sinks.iter().all(|v| v.decrypt_drops.auth == 10));
    for v in &stats.video_sinks {
        assert_eq!((v.decrypt_drops, v.frames_received, v.key_frames), (DecryptDrops { auth: 10, ..Default::default() }, 0, 0));
    }
    lo.close();
}

#[test]
fn pictures_that_open_again_after_failures_ask_for_a_key_frame() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = clip(BASELINE);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let mut seal = |unit: &[u8]| sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap();
    let pace = Duration::from_millis(10);
    // The sender's key comes late: its first pictures do not open.
    lo.send_units(&mut stream, &units[..10], &mut seal, pace);
    settle();
    assert_eq!(lo.feedback().key_frames, 0, "no key frame asked for while nothing opens");
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    settle();
    lo.send_units(&mut stream, &units[10..20], &mut seal, pace);
    std::thread::sleep(Duration::from_millis(300));
    assert!(lo.feedback().key_frames >= 1);
    lo.send_units(&mut stream, &units[20..], &mut seal, pace);
    let got = collector.pictures();
    assert_eq!(which(&got, &units, &stream, RecvCodec::H264), (30..60).collect::<Vec<_>>());
    let stats = lo.video_stats(|v| v.frames_received == 30 && v.plis > 0);
    assert_eq!((stats.decrypt_drops, stats.frames_dropped_incomplete), (DecryptDrops { no_key: 10, ..Default::default() }, 20));
    lo.close();
}

#[test]
fn a_consumer_that_takes_nothing_fills_its_queue_and_backlog_then_a_picture_is_dropped_and_a_key_frame_asked_for() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let units = clip(BASELINE);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let mut seal = |unit: &[u8]| sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap();
    // The backlog takes what can come while a missing packet is waited for, at most the longest
    // repair wait.
    let kept = VIDEO_FRAME_QUEUE + video::backlog_limits(video::buffer::repair_wait(None).longest).0;
    assert!(kept < 30);
    // Nobody takes the pictures yet.
    lo.send_units(&mut stream, &units[..30], &mut seal, Duration::from_millis(5));
    let stats = lo.video_stats(|v| v.frames_dropped_behind + v.frames_dropped_incomplete == (30 - kept) as u64);
    // The queue's pictures handed on, the backlog's waiting, the next dropped as behind, and the
    // rest while waiting for a key picture.
    assert_eq!((stats.frames_received, stats.frames_dropped_behind, stats.frames_dropped_incomplete), (VIDEO_FRAME_QUEUE as u64, 1, (29 - kept) as u64));
    std::thread::sleep(Duration::from_millis(300));
    assert!(lo.feedback().key_frames >= 1);
    let collector = Collector::new(sink.frames);
    lo.send_units(&mut stream, &units[30..], &mut seal, Duration::from_millis(15));
    assert_eq!(which(&collector.pictures(), &units, &stream, RecvCodec::H264), [(0..kept).collect::<Vec<_>>(), (30..60).collect()].concat());
    lo.close();
}

#[test]
fn an_audio_sink_and_a_video_sink_of_one_sender_share_one_replay_window() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let mic = lo.consume(opus_consumer("3", 1111), Some(SinkE2ee { sender: 21, source: SourceBinding { tag: 1, stream_key: None } }));
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = &clip(BASELINE)[..5];
    // The sender's pictures take counters 0 to 4. A second sealer of the sender's, with the same
    // kid from the same counter, seals ten Opus packets: the first five are replays of the
    // pictures' counters.
    let mut pictures = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    lo.send_units(&mut stream, units, &mut |unit| pictures.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap(), Duration::from_millis(10));
    assert_eq!(collector.pictures().len(), 5);
    let mut voice = sealer_of(21, 0);
    for n in 0..10u64 {
        lo.send(1111, n, 960 * n as u32, false, voice.encrypt(Codec::Opus, &pylon_e2ee::Source::mic(), &opus(1, n)).unwrap());
    }
    let got = lo.drain();
    assert_eq!(got.iter().map(|p| p.data.clone()).collect::<Vec<_>>(), (5..10).map(|n| opus(1, n)).collect::<Vec<_>>());
    let stats = lo.stats(|s| s.sinks.first().is_some_and(|a| a.packets == 10));
    assert_eq!(stats.sinks[0].sink, mic);
    assert_eq!(stats.sinks[0].decrypt_drops, DecryptDrops { replay: 5, ..Default::default() });
    lo.close();
}

#[test]
fn removing_a_video_sink_ends_its_pictures_and_frees_its_numbers() {
    let mut lo = Loopback::open_video(caps_video(), false);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), None);
    lo.connected();
    settle();
    let units = clip(BASELINE);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    lo.send_units(&mut stream, &units[..3], &mut |unit| unit.to_vec(), Duration::from_millis(10));
    std::thread::sleep(Duration::from_millis(200));
    lo.session.remove_sink(sink.id).unwrap();
    // What it sends after the removal is no sink's.
    lo.send_units(&mut stream, &units[3..10], &mut |unit| unit.to_vec(), Duration::from_millis(10));
    let mut got = Vec::new();
    loop {
        match sink.frames.recv_timeout(Duration::from_secs(2)) {
            Ok(frame) => got.push(frame.rtp_time),
            Err(error) => {
                assert_eq!(error, mpsc::RecvTimeoutError::Disconnected);
                break;
            }
        }
    }
    assert_eq!(got, (0..3).map(|n| stream.rtp_time(n)).collect::<Vec<_>>());
    assert!(lo.stats(|_| true).video_sinks.is_empty());
    assert_eq!(lo.session.remove_sink(sink.id), Err(Error::InvalidState("no such sink")));
    assert_eq!(lo.session.request_key_frame(sink.id), Err(Error::InvalidState("no such sink")));
    // Its mid, SSRC and RTX SSRC are free again.
    let again = lo.session.add_video_sink(VideoSinkParams { rtp_parameters: video_consumer(PT_BASELINE, "4", 5000, 5001), e2ee: None }).unwrap();
    assert_ne!(again.id, sink.id);
    lo.close();
}

#[test]
fn a_sink_received_again_under_its_old_ssrc_still_opens_its_pictures_after_the_sequence_numbers_wrapped() {
    // The node's consumer stays as it is while the session drops its sink and adds it again: its
    // packets go on under the same SSRC, their sequence numbers past a wrap the new sink never saw.
    // The packets' own encryption counts the wraps, so one that began to count again would open none.
    let mut lo = Loopback::open_video(caps_video(), true);
    let e2ee = || Some(SinkE2ee { sender: 21, source: webcam() });
    let first = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), e2ee());
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(first.frames);
    let units = clip(BASELINE);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let pace = Duration::from_millis(17);
    let mut seal = |unit: &[u8]| sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap();
    assert!(stream.seq <= u64::from(u16::MAX));
    lo.send_units(&mut stream, &units[..40], &mut seal, pace);
    assert!(stream.seq > u64::from(u16::MAX) + 1, "the sequence numbers wrapped: {}", stream.seq);
    assert_eq!(collector.pictures().len(), 40);
    lo.session.remove_sink(first.id).unwrap();
    let again = lo.session.add_video_sink(VideoSinkParams { rtp_parameters: video_consumer(PT_BASELINE, "4", 5000, 5001), e2ee: e2ee() }).unwrap();
    settle();
    let collector = Collector::new(again.frames);
    lo.send_units(&mut stream, &units[..10], &mut seal, pace);
    let got: Vec<(u32, Vec<u8>)> = collector.pictures().into_iter().map(|frame| (frame.rtp_time, frame.data)).collect();
    let want: Vec<(u32, Vec<u8>)> = units[..10].iter().enumerate().map(|(n, unit)| (stream.rtp_time(40 + n as u32), opened(unit))).collect();
    assert!(got == want, "pictures at {:?}, not {:?}", got.iter().map(|(at, _)| *at).collect::<Vec<_>>(), want.iter().map(|(at, _)| *at).collect::<Vec<_>>());
    let stats = lo.video_stats(|v| v.sink == again.id && v.frames_received == 10);
    assert_eq!((stats.packets_lost, stats.decrypt_drops), (0, DecryptDrops::default()));
    lo.close();
}

#[test]
fn every_refusal_of_a_video_sink_the_session_can_tell() {
    // Opened without video: refused, and the audio sinks are as they were.
    let mut lo = Loopback::open(caps_video(), true);
    let mic = SinkE2ee { sender: 21, source: SourceBinding { tag: 1, stream_key: None } };
    let cam = SinkE2ee { sender: 21, source: webcam() };
    let refused = lo.session.add_video_sink(VideoSinkParams { rtp_parameters: video_consumer(PT_BASELINE, "4", 5000, 5001), e2ee: Some(cam.clone()) });
    assert_eq!(refused.map(|_| ()), Err(Error::InvalidState("this call receives no video")));
    lo.consume(opus_consumer("3", 1111), Some(mic.clone()));
    lo.close();

    let mut lo = Loopback::open_video(caps_video(), true);
    let audio = lo.consume(opus_consumer("3", 1111), Some(mic.clone()));
    let video = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(cam.clone()));
    let add = |lo: &mut Loopback, rtp: Value, e2ee: Option<SinkE2ee>| lo.session.add_video_sink(VideoSinkParams { rtp_parameters: rtp, e2ee }).map(|_| ()).unwrap_err().to_string();
    let says = |error: String, what: &str| assert!(error.contains(what), "{what}: {error}");
    // Bindings that do not send pictures, a sink without its sender, a codec not received.
    for tag in [1, 4] {
        let e2ee = SinkE2ee { sender: 21, source: SourceBinding { tag, stream_key: (tag == 4).then(|| "s".into()) } };
        says(add(&mut lo, video_consumer(PT_BASELINE, "6", 6000, 6001), Some(e2ee)), &format!("source tag {tag} does not send pictures"));
    }
    says(add(&mut lo, video_consumer(PT_BASELINE, "6", 6000, 6001), None), "no sender and source");
    says(add(&mut lo, video_consumer(109, "6", 6000, 6001), Some(cam.clone())), "VP8 is not received here");
    let mut layered = video_consumer(101, "6", 6000, 6001);
    layered["encodings"][0]["scalabilityMode"] = json!("L3T3_KEY");
    says(add(&mut lo, layered, Some(cam.clone())), "AV1 with spatial layers is not received here");
    // The mid, the SSRC or the RTX SSRC of another sink, audio or video, either way round.
    says(add(&mut lo, video_consumer(PT_BASELINE, "3", 6000, 6001), Some(cam.clone())), "has mid 3");
    says(add(&mut lo, video_consumer(PT_BASELINE, "6", 1111, 6001), Some(cam.clone())), "already");
    says(add(&mut lo, video_consumer(PT_BASELINE, "6", 6000, 5001), Some(cam.clone())), "already");
    says(add(&mut lo, video_consumer(PT_BASELINE, "6", 5001, 6001), Some(cam.clone())), "already");
    let audio_on_rtx = lo.session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer("7", 5001), e2ee: Some(mic) });
    assert!(audio_on_rtx.unwrap_err().to_string().contains("already"));
    // A key frame for an audio sink, or a sink that is not there.
    assert_eq!(lo.session.request_key_frame(audio), Err(Error::InvalidState("not a video sink")));
    assert_eq!(lo.session.request_key_frame(SinkId(99)), Err(Error::InvalidState("no such sink")));
    assert_eq!(lo.session.request_key_frame(video.id), Ok(()));
    lo.close();

    // In the clear a sink has no keys to open with.
    let mut lo = Loopback::open_video(caps_video(), false);
    let refused = lo.session.add_video_sink(VideoSinkParams { rtp_parameters: video_consumer(PT_BASELINE, "4", 5000, 5001), e2ee: Some(cam) });
    assert!(matches!(refused, Err(Error::InvalidState(_))));
    lo.close();
}

#[test]
fn a_router_whose_audio_and_video_ids_clash_opens_and_refuses_every_video_sink() {
    let mut caps = caps_video();
    for e in caps["headerExtensions"].as_array_mut().unwrap() {
        if e["uri"] == "urn:ietf:params:rtp-hdrext:sdes:mid" && e["kind"] == "video" {
            e["preferredId"] = json!(3);
        }
    }
    let mut lo = Loopback::open_on(caps, false, true, PathFault::default());
    let refused = lo.session.add_video_sink(VideoSinkParams { rtp_parameters: video_consumer(PT_BASELINE, "4", 5000, 5001), e2ee: None });
    assert!(refused.unwrap_err().to_string().contains("video extension ids do not fit"));
    // Its audio goes on as before.
    lo.consume(opus_consumer("3", 1111), None);
    lo.connected();
    settle();
    for n in 0..10 {
        lo.send(1111, n, 960 * n as u32, false, opus(1, n));
    }
    assert!(lo.drain().len() >= 8);
    lo.close();
}

#[test]
fn pictures_and_voice_carry_their_senders_clock_once_it_reports() {
    let mut lo = Loopback::open_video(caps_video(), false);
    let mic = lo.consume(opus_consumer("3", 1111), None);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), None);
    lo.connected();
    settle();
    let reports = lo.session.sender_reports();
    let collector = Collector::new(sink.frames);
    let units = clip(BASELINE);
    let stream = VideoStream::new(5000, PT_BASELINE);
    // Two seconds of pictures and voice, stamped from the clock as a sender stamps its captures:
    // the stand-in's sender reports come within them.
    let start = Instant::now();
    let mut sent_at = HashMap::new();
    let mut seq = 100;
    for (n, unit) in units.iter().enumerate() {
        let rtp_time = 1_000u32.wrapping_add((start.elapsed().as_micros() * 9 / 100) as u32);
        sent_at.insert(rtp_time, SystemTime::now());
        let payloads = h264::packetize(unit, PAYLOAD_LIMIT);
        let count = payloads.len();
        for (k, payload) in payloads.into_iter().enumerate() {
            lo.send_video(&stream, (seq, rtp_time, k + 1 == count, payload), false);
            seq += 1;
        }
        for k in 0..2u64 {
            let seq = 2 * n as u64 + k;
            lo.send(1111, seq, 960 * seq as u32, false, opus(1, seq));
        }
        std::thread::sleep(Duration::from_millis(33));
    }
    let got = collector.pictures();
    assert_eq!(got.len(), 60);
    let video = reports.get(sink.id).expect("a sender report of the pictures");
    assert_eq!(video.clock_rate, 90_000);
    assert_eq!(reports.get(mic).map(|r| r.clock_rate), Some(48_000));
    // The last picture's capture time is the last report's mapping of its timestamp: no packet
    // came after it to bring another report.
    let last = got.last().unwrap();
    assert_eq!(last.capture_time, Some(video.capture_time(last.rtp_time)));
    // Each picture assembled after the first report has a capture time on the sender's clock,
    // near when the stand-in sent it (as near as the stand-in's reports map its timestamps: its
    // first was seen 37 ms off).
    let timed: Vec<(u32, SystemTime)> = got.iter().filter_map(|f| f.capture_time.map(|t| (f.rtp_time, t))).collect();
    assert!(timed.len() >= 20, "{} of 60 have a capture time", timed.len());
    for (rtp_time, capture) in timed {
        let sent = sent_at[&rtp_time];
        let off = capture.duration_since(sent).or_else(|e| Ok::<_, ()>(e.duration())).unwrap();
        assert!(off < Duration::from_millis(100), "picture at {rtp_time}: capture time {off:?} off its sending");
    }
    lo.close();
    assert_eq!(reports.get(sink.id).map(|r| r.clock_rate), Some(90_000), "kept by whoever holds them");
}

/// The 95th percentile and the largest of `delays`, in microseconds.
fn p95_and_max(mut delays: Vec<Duration>) -> (u128, u128) {
    delays.sort();
    let p95 = delays[delays.len() * 95 / 100].as_micros();
    (p95, delays.last().unwrap().as_micros())
}

#[test]
fn the_voices_arrival_stamps_keep_their_time_while_20_mbps_of_pictures_come() {
    let mut lo = Loopback::open_video(caps_video(), false);
    let mic = lo.consume(opus_consumer("3", 1111), None);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), None);
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    *lo.taps.timed.lock().unwrap() = Some((1111, HashMap::new()));
    // A key picture of 83 kB with its parameter sets (SPS 0, PPS 0, an I slice naming PPS 0), 30 a
    // second: 20 Mbps in 76 packets a picture, in the clear.
    let picture = [&[0u8, 0, 0, 1, 0x67, 0x42, 0xc0, 0x34, 0x80, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x80][..], &vec![0x5a; 83_000]].concat();
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let run = |lo: &Loopback, stream: &mut VideoStream, first_seq: u64, with_video: bool| {
        let start = Instant::now();
        for n in 0..150u64 {
            let due = start + Duration::from_millis(20 * n);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let seq = first_seq + n;
            lo.send(1111, seq, 960 * seq as u32, false, opus(1, seq));
            // A picture every 33 ms, its packets spread over the next 20 ms as a paced sender's.
            if with_video && n % 5 != 4 {
                for packet in stream.frame(&picture) {
                    lo.send_video(stream, packet, false);
                }
            }
        }
    };
    let delays = |lo: &Loopback, got: &[ReceivedAudio]| -> Vec<Duration> {
        let sent = lo.taps.timed.lock().unwrap();
        let sent = &sent.as_ref().unwrap().1;
        got.iter().filter(|p| p.sink == mic).filter_map(|p| sent.get(&p.seq).map(|at| p.arrival.saturating_duration_since(*at))).collect()
    };
    run(&lo, &mut stream, 0, false);
    let quiet = delays(&lo, &lo.drain());
    run(&lo, &mut stream, 150, true);
    let busy = delays(&lo, &lo.drain());
    let pictures = collector.quiet(Duration::from_millis(500)).len();
    let stats = lo.stats(|s| s.video_sinks.first().is_some_and(|v| v.packets >= 120 * 76 * 9 / 10));
    let video = &stats.video_sinks[0];
    let (quiet, busy) = (p95_and_max(quiet), p95_and_max(busy));
    eprintln!(
        "voice delay from the stand-in's send to the arrival stamp, p95 and max in µs: alone {quiet:?}, beside 20 Mbps of pictures {busy:?}; pictures {pictures} of 120, packets {} lost {}",
        video.packets, video.packets_lost
    );
    // The pictures did come at that rate, through to the sink's consumer.
    assert!(video.packets >= 120 * 76 * 9 / 10, "{video:?}");
    assert!(pictures >= 108, "{pictures} pictures of 120");
    // The voices' stamps are taken within a millisecond or two of their sending either way: no
    // voice packet waits behind a stream's worth of pictures.
    assert!(busy.0 <= quiet.0 + 2_000, "p95 {} µs beside pictures against {} µs alone", busy.0, quiet.0);
    assert!(busy.1 <= 20_000, "the latest voice packet's stamp came {} µs after it was sent", busy.1);
    lo.close();
}

#[test]
fn video_sink_stats_reads_live_counters_before_a_stats_tick() {
    let mut lo = Loopback::open_video(caps_video(), false);
    let mic = lo.consume(opus_consumer("0", 1111), None);
    lo.connected();
    // Wait for a stats tick so the video sink's pictures all land before the next one.
    let _ = lo.stats(|_| true);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "1", 5000, 5001), None);
    let units = &clip(BASELINE)[..5];
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let sent = lo.send_units(&mut stream, units, &mut |u| u.to_vec(), Duration::from_millis(10));
    for _ in 0..units.len() {
        sink.frames.recv_timeout(Duration::from_millis(500)).expect("each picture arrives");
    }
    let mut saw_stats = false;
    while let Ok(event) = lo.events.try_recv() {
        if matches!(event, RecvEvent::Stats(_)) {
            saw_stats = true;
        }
    }
    assert!(!saw_stats, "the pictures should finish before the next 1 s stats tick");

    let live = lo.session.video_sink_stats(sink.id).expect("live counters for the video sink");
    assert_eq!(live.sink, sink.id);
    assert_eq!(live.frames_received, units.len() as u64);
    assert!(live.packets >= sent, "packets {} < sent {sent}", live.packets);
    assert!(live.bytes > 0, "bytes should be above zero: {live:?}");
    assert!(lo.session.video_sink_stats(mic).is_none(), "audio sink has no video counters");
    assert!(lo.session.video_sink_stats(SinkId(9999)).is_none(), "unknown sink has no counters");

    lo.session.remove_sink(sink.id).unwrap();
    assert!(lo.session.video_sink_stats(sink.id).is_none(), "removed sink has no counters");
    lo.close();
}

#[test]
fn two_losses_within_key_frame_interval_send_one_request() {
    let mut lo = Loopback::open_video(caps_video(), true);
    let sink = lo.consume_video(video_consumer(PT_BASELINE, "4", 5000, 5001), Some(SinkE2ee { sender: 21, source: webcam() }));
    lo.session.set_key(21, 1, 0, video_key(21)).unwrap();
    lo.connected();
    settle();
    let collector = Collector::new(sink.frames);
    let units = clip(BASELINE);
    let mut sealer = sealer_of(21, 0);
    let mut stream = VideoStream::new(5000, PT_BASELINE);
    let pace = Duration::from_millis(16);
    for (n, unit) in units[..12].iter().enumerate() {
        let sealed = sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap();
        for (k, packet) in stream.frame(&sealed).into_iter().enumerate() {
            // The first packets of pictures 5 and 7 are never sent, so the node cannot resend them.
            if !((n == 5 || n == 7) && k == 0) {
                lo.send_video(&stream, packet, false);
            }
        }
        std::thread::sleep(pace);
    }
    // The sender answers the first request immediately with a key picture and continues.
    let began = Instant::now();
    while lo.feedback().key_frames == 0 {
        assert!(began.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(1));
    }
    let first = Instant::now();
    stream.frames = 30;
    lo.send_units(&mut stream, &units[30..], &mut |unit| sealer.encrypt(Codec::H264, &pylon_e2ee::Source::webcam(), unit).unwrap(), pace);
    let mut extra_at = Vec::new();
    let mut seen = 1;
    while first.elapsed() < Duration::from_millis(1500) {
        let now = lo.feedback().key_frames;
        if now > seen {
            extra_at.push(first.elapsed().as_millis());
            seen = now;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let got = collector.pictures();
    let after: Vec<usize> = got.iter().skip(5).map(|f| units.iter().position(|u| opened(u) == f.data).unwrap()).collect();
    assert_eq!(after, (30..60).collect::<Vec<_>>());
    lo.close();
    assert_eq!(seen, 1, "extra key frame requests at {extra_at:?} ms after the key picture answered the first");
}
