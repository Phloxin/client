// The microphone session against a stand-in for the node on loopback: a str0m, ICE-lite and the
// DTLS server, that takes the session's packets as the node's producer would and records them,
// and, to close the loop, relays them on a second transport, as the node's consumer would, to a
// receiving session.

use std::{
    net::UdpSocket,
    sync::{
        Mutex,
        atomic::AtomicBool,
    },
    time::Duration,
};

use serde_json::json;
use str0m::{
    Candidate,
    config::Fingerprint,
    ice::IceCreds,
    net::{Protocol, Receive},
    rtp::RtpPacket,
};

use super::*;
use crate::{
    AudioSinkParams, RecvEvent, RecvParams, RecvSession, SinkE2ee, SourceBinding,
    audio::{AudioFrameSink, ToneAudioSource, opus::OpusDecoder},
    engine::tests as engine,
    wire::{
        RecvWire,
        tests::{caps_opus, opus_consumer},
    },
};

const KEY: [u8; KEY_LEN] = [0x42; KEY_LEN];
const NEXT_KEY: [u8; KEY_LEN] = [0x17; KEY_LEN];
/// The sender's client id, for the receiving session's keys.
const SENDER: u64 = 378_986_376_470_724_608;
/// The relayed consumer's mid and SSRC.
const CONSUMER: (&str, u32) = ("3", 3_000_000_001);

/// One packet as the stand-in got it.
#[derive(Clone, Debug)]
struct Got {
    seq: u64,
    timestamp: u32,
    marker: bool,
    level: Option<i8>,
    voice: Option<bool>,
    mid: Option<String>,
    ssrc: u32,
    pt: u8,
    payload: Vec<u8>,
    /// When its datagram was read.
    at: Instant,
}

impl Got {
    fn of(packet: &RtpPacket) -> Got {
        let ext = &packet.header.ext_vals;
        Got {
            seq: *packet.seq_no,
            timestamp: packet.header.timestamp,
            marker: packet.header.marker,
            level: ext.audio_level,
            voice: ext.voice_activity,
            mid: ext.mid.map(|mid| mid.to_string()),
            ssrc: *packet.header.ssrc,
            pt: *packet.header.payload_type,
            payload: packet.payload.to_vec(),
            at: packet.timestamp,
        }
    }
}

/// A stand-in transport: the router's Opus and its audio extensions, the transport's parameters
/// as the node sends them.
fn stand_in(caps: &Value) -> (Rtc, UdpSocket, Value) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let wire = RecvWire::from_router_capabilities(caps).unwrap();
    let mut exts = ExtensionMap::empty();
    if let Some(id) = wire.mid_id {
        exts.set(id, Extension::RtpMid);
    }
    if let Some(id) = wire.twcc_id {
        exts.set(id, Extension::TransportSequenceNumber);
    }
    if let Some(id) = wire.audio_level_id {
        exts.set(id, Extension::AudioLevel);
    }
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
        "id": "loopback",
        "ice_parameters": { "usernameFragment": credentials.ufrag, "password": credentials.pass, "iceLite": true },
        "ice_candidates": [{ "foundation": "udpcandidate", "priority": 1, "address": "127.0.0.1", "port": address.port(), "type": "host", "protocol": "udp" }],
        "dtls_parameters": { "role": "auto", "fingerprints": [{ "algorithm": "sha-256", "value": fingerprint }] },
    });
    (rtc, socket, transport)
}

/// Gives a stand-in the session's DTLS fingerprint and starts it as the DTLS server.
fn accept(rtc: &mut Rtc, dtls_parameters: &Value) {
    let fingerprint = dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
    let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
    let mut api = rtc.direct_api();
    api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
    api.start_dtls(false).unwrap();
}

/// One stand-in transport on its socket, run a step at a time.
struct Side {
    rtc: Rtc,
    socket: engine::StandInSocket,
    told: bool,
    /// The path to the session is cut: nothing gets through either way.
    cut: Arc<AtomicBool>,
}

impl Side {
    fn new(rtc: Rtc, socket: UdpSocket, cut: Arc<AtomicBool>) -> Side {
        Side { rtc, socket: engine::StandInSocket::new(socket), told: false, cut }
    }

    /// Takes new ICE credentials, as the node does for `RestartIce`: its `IceRestarted` answer's
    /// `ice_parameters`. Unlike the node, it no longer takes the old ones.
    fn restart_ice(&mut self) -> Value {
        let creds = IceCreds::new();
        self.rtc.direct_api().set_local_ice_credentials(creds.clone());
        json!({ "usernameFragment": creds.ufrag, "password": creds.pass, "iceLite": true })
    }

    fn is_cut(&self) -> bool {
        self.cut.load(Ordering::SeqCst)
    }

    /// The instant of the datagram just read, unless the path is cut. Open on both sides of that
    /// instant, so it lies before `Loopback::cut_path`'s of a cut to come and after
    /// `Loopback::mend_path`'s of the last mend, however long this thread was held up.
    fn takes(&self) -> Option<Instant> {
        if self.is_cut() {
            return None;
        }
        let at = Instant::now();
        (!self.is_cut()).then_some(at)
    }

    /// Polls, sends, reads one datagram and hands its timers their due; the packets that came.
    fn step(&mut self, buffer: &mut [u8], got: &mut Vec<RtpPacket>, remote: &Mutex<Option<(f32, u64)>>) {
        let timeout = loop {
            match self.rtc.poll_output().unwrap() {
                Output::Timeout(at) => break at,
                Output::Transmit(transmit) => {
                    if !self.is_cut() {
                        let _ = self.socket.send_to(&transmit.contents, transmit.destination);
                    }
                }
                Output::Event(RtcEvent::RtpPacket(packet)) => got.push(packet),
                Output::Event(RtcEvent::MediaIngressStats(stats)) => {
                    *remote.lock().unwrap() = Some((stats.loss.unwrap_or(0.0), stats.packets));
                }
                Output::Event(_) => {}
            }
        };
        let local = self.socket.local_addr().unwrap();
        if let Ok((len, source)) = self.socket.recv_from(buffer)
            && let Some(at) = self.takes()
        {
            // str0m answers only a peer whose ufrag it was told, which the node does not check:
            // it is taken from the session's first binding request.
            if !self.told && let Some(ufrag) = engine::stun_remote_ufrag(&buffer[..len]) {
                self.rtc.direct_api().set_remote_ice_credentials(IceCreds { ufrag, pass: String::new() });
                self.told = true;
            }
            if let Ok(receive) = Receive::new(Protocol::Udp, source, local, &buffer[..len]) {
                self.rtc.handle_input(Input::Receive(at, receive)).unwrap();
            }
        }
        let now = Instant::now();
        if timeout <= now {
            self.rtc.handle_input(Input::Timeout(now)).unwrap();
        }
    }
}

/// A microphone session toward a running stand-in, and with `relay` a receiving session the
/// stand-in forwards the microphone to.
struct Loopback {
    mic: MicSession,
    opened: MicOpened,
    events: Receiver<MicEvent>,
    got: Arc<Mutex<Vec<Got>>>,
    /// The ingress report of the producer side: loss and packets.
    ingress: Arc<Mutex<Option<(f32, u64)>>>,
    recv: Option<(RecvSession, Receiver<RecvEvent>, Receiver<crate::ReceivedAudio>)>,
    /// The path between the microphone and the producer's side is cut.
    cut: Arc<AtomicBool>,
    /// Has the producer's side take new ICE credentials; answers with its `ice_parameters`.
    restart: Sender<Sender<Value>>,
    stop: Arc<AtomicBool>,
    node: Option<JoinHandle<()>>,
}

impl Loopback {
    fn open(e2ee: Option<E2eeParams>, opus: MicOpus, relay: bool) -> Loopback {
        let caps = caps_opus();
        let (mut producer, socket, transport) = stand_in(&caps);
        let (mic, opened, events) = MicSession::open(MicParams { router_rtp_capabilities: caps.clone(), transport, e2ee: e2ee.clone(), opus }).unwrap();
        accept(&mut producer, &opened.dtls_parameters);
        // The node's producer: the microphone's mid.
        producer.direct_api().declare_media(MIC_MID.into(), MediaKind::Audio);
        let pt = MicWire::from_router_capabilities(&caps).unwrap().pt;
        let cut = Arc::new(AtomicBool::new(false));
        let producer = Side::new(producer, socket, cut.clone());

        let (consumer, recv) = if relay {
            let (mut consumer, socket, transport) = stand_in(&caps);
            let (mut session, recv_opened, recv_events, packets) = RecvSession::open(RecvParams { router_rtp_capabilities: caps.clone(), transport, e2ee: e2ee.is_some(), video: false }).unwrap();
            accept(&mut consumer, &recv_opened.dtls_parameters);
            let sink_e2ee = e2ee.as_ref().map(|_| SinkE2ee { sender: SENDER, source: SourceBinding { tag: 1, stream_key: None } });
            session.add_audio_sink(AudioSinkParams { rtp_parameters: opus_consumer(CONSUMER.0, CONSUMER.1), e2ee: sink_e2ee }).unwrap();
            if let Some(e2ee) = &e2ee {
                session.set_key(SENDER, e2ee.format, e2ee.epoch, e2ee.key).unwrap();
            }
            {
                let mut api = consumer.direct_api();
                api.declare_media(CONSUMER.0.into(), MediaKind::Audio);
                api.declare_stream_tx(Ssrc::from(CONSUMER.1), None, CONSUMER.0.into(), None);
            }
            (Some(Side::new(consumer, socket, Arc::new(AtomicBool::new(false)))), Some((session, recv_events, packets)))
        } else {
            (None, None)
        };

        let got = Arc::new(Mutex::new(Vec::new()));
        let ingress = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (restart, restarts) = mpsc::channel();
        let node = {
            let (got, ingress, stop) = (got.clone(), ingress.clone(), stop.clone());
            std::thread::spawn(move || run_node(producer, consumer, pt, got, ingress, restarts, stop))
        };
        Loopback { mic, opened, events, got, ingress, recv, cut, restart, stop, node: Some(node) }
    }

    /// Cuts the path between the microphone and the producer's side. Every packet that still got
    /// through was read before the instant returned.
    fn cut_path(&self) -> Instant {
        self.cut.store(true, Ordering::SeqCst);
        Instant::now()
    }

    /// Mends the path. Every packet that gets through again is read after the instant returned.
    fn mend_path(&self) -> Instant {
        let at = Instant::now();
        self.cut.store(false, Ordering::SeqCst);
        at
    }

    /// Has the producer's side take new ICE credentials, as the node does for `RestartIce`: its
    /// `IceRestarted` answer's `ice_parameters`.
    fn restart_node(&self) -> Value {
        let (answer, ice) = mpsc::channel();
        self.restart.send(answer).unwrap();
        ice.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    /// The next event `wanted` takes, within 5 s.
    fn event(&self, wanted: impl Fn(&MicEvent) -> bool) -> MicEvent {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) if wanted(&event) => break event,
                Ok(MicEvent::Closed(reason)) => panic!("closed: {reason:?}"),
                Ok(_) => {}
                Err(error) => panic!("no such event: {error}"),
            }
        }
    }

    fn stats(&self, wanted: impl Fn(&MicStats) -> bool) -> MicStats {
        match self.event(|e| matches!(e, MicEvent::Stats(stats) if wanted(stats))) {
            MicEvent::Stats(stats) => stats,
            _ => unreachable!(),
        }
    }

    fn got(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }

    /// Stops the stand-in and closes the sessions: the microphone's events left.
    fn close(mut self) -> Vec<MicEvent> {
        self.stop.store(true, Ordering::Relaxed);
        self.node.take().unwrap().join().unwrap();
        self.mic.close();
        if let Some((mut session, _, _)) = self.recv.take() {
            session.close();
        }
        self.events.try_iter().collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn run_node(mut producer: Side, mut consumer: Option<Side>, pt: u8, got: Arc<Mutex<Vec<Got>>>, ingress: Arc<Mutex<Option<(f32, u64)>>>, restarts: Receiver<Sender<Value>>, stop: Arc<AtomicBool>) {
    let mut buffer = vec![0u8; 2000];
    let unused = Mutex::new(None);
    while !stop.load(Ordering::Relaxed) {
        for answer in restarts.try_iter() {
            let _ = answer.send(producer.restart_ice());
        }
        let mut packets = Vec::new();
        producer.step(&mut buffer, &mut packets, &ingress);
        for packet in &packets {
            got.lock().unwrap().push(Got::of(packet));
        }
        if let Some(consumer) = &mut consumer {
            // As mediasoup's consumer: the producer's packets as they came, on the consumer's
            // SSRC, the level beside them.
            for packet in packets {
                let ext = &packet.header.ext_vals;
                let ext_vals = ExtensionValues { audio_level: ext.audio_level, voice_activity: ext.voice_activity, ..Default::default() };
                let write = RtpWrite::new(pt.into(), packet.seq_no, packet.header.timestamp, Instant::now(), packet.payload).marker(packet.header.marker).nackable(false).ext_vals(ext_vals);
                if let Some(stream) = consumer.rtc.direct_api().stream_tx(&Ssrc::from(CONSUMER.1)) {
                    stream.write_rtp(write);
                }
            }
            consumer.step(&mut buffer, &mut Vec::new(), &unused);
        }
    }
}

fn speech_e2ee(epoch: u8, key: [u8; KEY_LEN]) -> E2eeParams {
    E2eeParams { format: 1, epoch, key, kid: 33, counter: 1_000, source: SourceBinding { tag: 1, stream_key: None } }
}

fn beeps() -> Box<dyn AudioSource> {
    Box::new(ToneAudioSource::new(Instant::now()).beeps(440.0, Duration::from_millis(300)))
}

/// Waits `ms` in real time.
fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Pairs of packets numbered one after the other: the timestamp step between them.
fn steps(got: &[Got]) -> Vec<(usize, u32)> {
    got.windows(2).enumerate().filter(|(_, w)| w[1].seq == w[0].seq + 1).map(|(n, w)| (n, w[1].timestamp.wrapping_sub(w[0].timestamp))).collect()
}

#[test]
fn open_signals_a_microphone_as_the_electron_client_does() {
    let caps = caps_opus();
    let transport = engine::params().transport;
    let (mic, opened, _events) = MicSession::open(MicParams { router_rtp_capabilities: caps.clone(), transport: transport.clone(), e2ee: None, opus: MicOpus::default() }).unwrap();
    assert_eq!(opened.dtls_parameters["role"], "client");
    let rtp = &opened.rtp_parameters;
    assert_eq!(rtp["mid"], "0");
    let codec = &rtp["codecs"][0];
    assert_eq!(rtp["codecs"].as_array().unwrap().len(), 1);
    assert_eq!((codec["mimeType"].as_str(), codec["payloadType"].as_u64(), codec["clockRate"].as_u64(), codec["channels"].as_u64()), (Some("audio/opus"), Some(100), Some(48_000), Some(2)));
    assert_eq!(codec["parameters"], json!({ "minptime": 10, "useinbandfec": 1, "sprop-stereo": 0, "usedtx": 1, "ptime": 20 }));
    // No NACK: nothing resends Opus.
    assert_eq!(codec["rtcpFeedback"], json!([{ "type": "transport-cc", "parameter": "" }]));
    let extensions: Vec<(&str, u64)> = rtp["headerExtensions"].as_array().unwrap().iter().map(|e| (e["uri"].as_str().unwrap(), e["id"].as_u64().unwrap())).collect();
    assert_eq!(
        extensions,
        vec![
            ("urn:ietf:params:rtp-hdrext:sdes:mid", 1),
            ("urn:ietf:params:rtp-hdrext:ssrc-audio-level", 6),
            ("http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01", 5),
        ]
    );
    let encoding = &rtp["encodings"][0];
    assert!(encoding["ssrc"].as_u64().is_some_and(|ssrc| ssrc != 0 && ssrc <= u64::from(u32::MAX)));
    assert_eq!(encoding["maxBitrate"], 96_000);
    assert_eq!(rtp["rtcp"]["cname"].as_str().map(str::len), Some(20));
    assert_eq!(rtp["rtcp"]["reducedSize"], true);
    drop(mic);

    // The Hi-Fi profile: stereo, no DTX, its own ceiling.
    let (_mic, hifi, _) = MicSession::open(MicParams { router_rtp_capabilities: caps.clone(), transport: transport.clone(), e2ee: None, opus: MicOpus::HIFI }).unwrap();
    assert_eq!(hifi.rtp_parameters["codecs"][0]["parameters"], json!({ "minptime": 10, "useinbandfec": 1, "sprop-stereo": 1, "usedtx": 0, "ptime": 20 }));
    assert_eq!(hifi.rtp_parameters["encodings"][0]["maxBitrate"], 128_000);

    // A router without the audio level or transport-wide numbers for audio: neither is signalled.
    let mut bare = caps.clone();
    bare["headerExtensions"]
        .as_array_mut()
        .unwrap()
        .retain(|e| e["kind"] != "audio" || e["uri"] == "urn:ietf:params:rtp-hdrext:sdes:mid");
    let (_mic, bare, _) = MicSession::open(MicParams { router_rtp_capabilities: bare, transport, e2ee: None, opus: MicOpus::default() }).unwrap();
    assert_eq!(bare.rtp_parameters["headerExtensions"].as_array().unwrap().len(), 1);
    assert_eq!(bare.rtp_parameters["codecs"][0]["rtcpFeedback"], json!([]));
}

#[test]
fn parameters_it_cannot_use_are_errors() {
    let caps = caps_opus();
    let transport = engine::params().transport;
    let open = |opus: MicOpus, e2ee: Option<E2eeParams>| MicSession::open(MicParams { router_rtp_capabilities: caps.clone(), transport: transport.clone(), e2ee, opus }).map(|_| ());
    assert!(open(MicOpus { bitrate: 5_999, ..MicOpus::SPEECH }, None).is_err());
    assert!(open(MicOpus { bitrate: 510_001, ..MicOpus::SPEECH }, None).is_err());
    assert!(open(MicOpus { ptime_ms: 40, ..MicOpus::SPEECH }, None).is_err());
    // Only the microphone's binding.
    let stream_audio = E2eeParams { source: SourceBinding { tag: 4, stream_key: Some("1:2:abc".into()) }, ..speech_e2ee(0, KEY) };
    assert!(open(MicOpus::SPEECH, Some(stream_audio)).is_err());
    assert!(open(MicOpus::SPEECH, Some(E2eeParams { format: 9, ..speech_e2ee(0, KEY) })).is_err());
    assert!(open(MicOpus::SPEECH, Some(speech_e2ee(0, KEY))).is_ok());
    // A router without stereo Opus has nothing to send it on.
    let mut no_opus = caps.clone();
    no_opus["codecs"].as_array_mut().unwrap().retain(|c| c["mimeType"] != "audio/opus");
    assert!(MicSession::open(MicParams { router_rtp_capabilities: no_opus, transport: transport.clone(), e2ee: None, opus: MicOpus::SPEECH }).is_err());
    // Without E2EE there is no key to replace.
    let (mic, _, _) = MicSession::open(MicParams { router_rtp_capabilities: caps.clone(), transport, e2ee: None, opus: MicOpus::SPEECH }).unwrap();
    assert!(mic.set_key(1, 1, KEY).is_err());
}

#[test]
fn the_speech_and_hifi_profiles_encode_as_libwebrtc_sets_a_microphone_up() {
    assert_eq!(MicOpus::default(), MicOpus::SPEECH);
    let speech = MicOpus::SPEECH.settings();
    assert_eq!((speech.bitrate, speech.ptime_ms, speech.channels, speech.application, speech.fec, speech.dtx, speech.complexity), (96_000, 20, 1, OpusApplication::Voip, true, true, 9));
    let hifi = MicOpus::HIFI.settings();
    assert_eq!((hifi.bitrate, hifi.channels, hifi.application, hifi.fec, hifi.dtx), (128_000, 2, OpusApplication::Audio, true, false));
}

#[test]
fn only_the_first_dtx_packet_of_a_silence_is_sent_and_voice_is_flagged_as_libwebrtc_flags_it() {
    let mut gate = DtxGate::default();
    // Speech, then silence: the first header-only packet goes, as not voice; the next 19 not.
    assert_eq!(gate.take(120), Some(true));
    assert_eq!(gate.take(1), Some(false));
    for _ in 0..19 {
        assert_eq!(gate.take(1), None);
    }
    // libopus's refresh after 20 DTX packets is sent and is not voice; the DTX packet after it is
    // the first of a silence again.
    assert_eq!(gate.take(40), Some(false));
    assert_eq!(gate.take(2), Some(false));
    assert_eq!(gate.take(1), None);
    // Speech again.
    assert_eq!(gate.take(100), Some(true));
    assert_eq!(gate.take(100), Some(true));
    // A refresh that comes sooner than 20 is voice: only the 20th is libopus's noise update.
    let mut gate = DtxGate::default();
    assert_eq!(gate.take(1), Some(false));
    assert_eq!(gate.take(1), None);
    assert_eq!(gate.take(50), Some(true));
}

#[test]
fn the_marker_is_on_the_first_voice_packet_and_on_voice_after_silence() {
    let mut marker = MarkerBit::default();
    assert!(marker.of(true));
    assert!(!marker.of(true));
    assert!(!marker.of(false));
    assert!(!marker.of(false));
    assert!(marker.of(true));
    assert!(!marker.of(true));
    // A first packet that is not voice is not marked, the voice after it is.
    let mut marker = MarkerBit::default();
    assert!(!marker.of(false));
    assert!(marker.of(true));
}

#[test]
fn a_packets_level_averages_the_frames_since_the_last_one_sent() {
    let mut level = LevelSum::default();
    assert_eq!(level.take(), MIN_LEVEL);
    level.add(Some(9));
    assert_eq!(level.take(), 9);
    // A loud frame after quiet ones not sent: the mean of their mean squares, -9 dBov + 10 log 4.
    for _ in 0..3 {
        level.add(Some(127));
    }
    level.add(Some(9));
    assert_eq!(level.take(), 15);
    level.add(None);
    assert_eq!(level.take(), MIN_LEVEL);
}

#[test]
fn a_beeping_microphone_sends_its_level_voice_and_dtx_silences_as_libwebrtc_does() {
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(beeps()).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(3_300);
    let stats = lo.stats(|s| s.frames_sent > 100);
    let got = lo.got();
    assert!(got.len() > 60, "{}", got.len());
    let ssrc = lo.opened.rtp_parameters["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
    // The mid goes with the first packets, until the node's reports show it knows the SSRC.
    assert!(got.iter().all(|p| p.ssrc == ssrc && p.pt == 100 && p.mid.as_deref().is_none_or(|mid| mid == "0")));
    assert_eq!(got[0].mid.as_deref(), Some("0"));
    // In the clear: libopus's packets as they are.
    let mut decoder = OpusDecoder::new();
    assert!(got.iter().all(|p| decoder.decode(&p.payload).is_ok()));
    // Every packet has its level and voice flag. The beep is voice at -9 dBov (the first after a
    // silence a little quieter, averaged with the frames not sent); the first DTX packet of each
    // silence is silence and not voice. The silent packets before DTX sets in are voice to
    // libwebrtc too: it flags by the packet, not by the level.
    for p in &got {
        let (level, voice) = (p.level.unwrap(), p.voice.unwrap());
        if p.payload.len() <= 2 {
            assert!(!voice, "{p:?}");
            assert_eq!(level, -127, "{p:?}");
        }
        assert!(level == -127 || ((-30..=-9).contains(&level) && voice), "{p:?}");
    }
    // Sequence numbers run on without a gap; the timestamps step by 960, and jump over each
    // silence after its first DTX packet, by whole frames.
    let steps = steps(&got);
    assert!(steps.len() + 3 >= got.len(), "{} of {}", steps.len(), got.len());
    let jumps: Vec<&(usize, u32)> = steps.iter().filter(|(_, step)| *step != 960).collect();
    assert!(!jumps.is_empty());
    for (n, step) in &jumps {
        assert!(step % 960 == 0 && *step > 960, "{step}");
        assert!(got[*n].payload.len() <= 2 || got[*n].voice == Some(false), "{:?}", got[*n]);
    }
    // About 15 packets a second of the beep (300 ms), and about 10 more of voice: the silence
    // libopus encodes before it goes into DTX. Well under 50 packets a second on the wire.
    let seconds = (got.last().unwrap().at - got[0].at).as_secs_f64();
    let beep = got.iter().filter(|p| p.level.is_some_and(|level| level > -127)).count() as f64;
    let voice = got.iter().filter(|p| p.voice == Some(true)).count() as f64;
    assert!((beep / seconds - 15.0).abs() < 3.0, "{beep} in {seconds} s");
    assert!(voice / seconds > 15.0 && voice / seconds < 30.0, "{voice} in {seconds} s");
    assert!((got.len() as f64) / seconds < 35.0, "{} in {seconds} s", got.len());
    // The marker on each beep's first packet, which follows the silence.
    let markers: Vec<&Got> = got.iter().filter(|p| p.marker).collect();
    assert!(markers.iter().all(|p| p.voice == Some(true)));
    assert!(markers.len() + 1 >= seconds as usize, "{} in {seconds} s", markers.len());
    // The statistics count it all.
    assert!(stats.frames_skipped_dtx > 0 && stats.dtx_frames_sent > 0, "{stats:?}");
    assert_eq!(stats.frames_encoded, stats.frames_sent + stats.frames_skipped_dtx + stats.frames_dropped_encryption);
    assert!(stats.packets_sent >= stats.frames_sent - 2 && stats.bytes_sent > 0, "{stats:?}");
    assert_eq!(stats.encoder_bitrate_bps, 96_000);
    let later = lo.stats(|s| s.loss_fraction.is_some() && s.jitter_ms.is_some() && s.rtt_ms.is_some());
    assert!(later.loss_fraction.unwrap() < 0.05, "{later:?}");
    assert!(later.bitrate_bps > 10_000 && later.bitrate_bps < 120_000, "{later:?}");
    assert!(lo.ingress.lock().unwrap().is_some_and(|(_, packets)| packets > 50));
    let events = lo.close();
    assert!(events.contains(&MicEvent::Closed(CloseReason::Requested)), "{events:?}");
}

#[test]
fn a_microphone_fed_with_pcm_reaches_a_receiving_session_sealed_as_the_same_audio_on_its_timeline() {
    let mut lo = Loopback::open(Some(speech_e2ee(1, KEY)), MicOpus::SPEECH, true);
    let (mut producer, source) = crate::audio::pcm_queue(1, 32).unwrap();
    lo.mic.start(Box::new(source)).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    // A capture's thread: 10 ms blocks of a sweep, each stamped as it is handed over, for 2 s.
    let block = crate::audio::PCM_BLOCK_FRAMES;
    let sweep = |n: usize| ((std::f64::consts::TAU * (200.0 * n as f64 / 48_000.0 + 500.0 * (n as f64 / 48_000.0).powi(2))).sin() * 0.5) as f32;
    let sent: Vec<f32> = (0..200 * block).map(sweep).collect();
    let start = Instant::now();
    let mut taken = 0;
    for (n, samples) in sent.chunks(block).enumerate() {
        let due = start + Duration::from_millis(10 * n as u64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        taken += usize::from(producer.push(samples, due, false).is_ok());
    }
    wait(200);
    let (_, _, packets) = lo.recv.as_ref().unwrap();
    let got: Vec<crate::ReceivedAudio> = packets.try_iter().collect();
    lo.close();
    // The source started once the transport was up: the blocks before were not taken.
    assert!(taken > 150, "{taken}");
    assert!(got.len() + 2 >= taken / 2, "{} packets of {taken} blocks", got.len());
    // A sweep is never silent: a full packet every 20 ms, voice at -9 dBov, timestamps 960 apart.
    assert!(got.iter().all(|p| p.data.len() > 2 && p.audio_level.is_some_and(|l| l.voice && l.dbov == -9)), "{:?}", got.iter().map(|p| p.audio_level).collect::<Vec<_>>());
    assert!(got.windows(2).all(|w| w[1].extended_seq == w[0].extended_seq + 1 && w[1].timestamp.wrapping_sub(w[0].timestamp) == 960));
    // Opened and decoded, the sweep comes back: the stretch of it the packets carry, found by
    // correlation, within what Opus changes.
    let mut decoder = OpusDecoder::new();
    let decoded: Vec<f32> = got.iter().flat_map(|p| decoder.decode(&p.data).unwrap().chunks(2).map(|pair| pair[0]).collect::<Vec<_>>()).collect();
    let probe = &decoded[4_800..4_800 + 9_600];
    // The blocks not taken were the first ones, before the source started.
    let expected = (200 - taken) * block + 4_800 - 312;
    let (mut best, mut at) = (f64::MIN, 0);
    for offset in expected - 960..(expected + 960).min(sent.len() - probe.len()) {
        let (mut ab, mut aa, mut bb) = (0f64, 0f64, 0f64);
        for (x, y) in sent[offset..offset + probe.len()].iter().zip(probe) {
            ab += f64::from(*x) * f64::from(*y);
            aa += f64::from(*x) * f64::from(*x);
            bb += f64::from(*y) * f64::from(*y);
        }
        let c = ab / (aa * bb).sqrt().max(1e-12);
        if c > best {
            (best, at) = (c, offset);
        }
    }
    assert!(best > 0.98, "correlation {best} at {at}");
    // Within half a millisecond: the codec's delay is 312 samples give or take its resampler's.
    assert!(at.abs_diff(expected) <= 24, "{at} against {expected}");
}

#[test]
fn the_voice_flag_is_told_once_for_each_change_of_the_packets_sent_and_as_off_when_paused() {
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(beeps()).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(2_500);
    lo.mic.set_paused(true).unwrap();
    wait(200);
    let got = lo.got();
    let events = lo.close();
    let told: Vec<bool> = events.iter().filter_map(|e| if let MicEvent::Voice(voice) = e { Some(*voice) } else { None }).collect();
    // The packets' own flags, each change of them once: the first voice packet, the first that is
    // not, and so on.
    let mut changes = Vec::new();
    let mut last = false;
    for voice in got.iter().map(|p| p.voice.unwrap()) {
        if voice != last {
            changes.push(voice);
            last = voice;
        }
    }
    assert!(changes.len() >= 4, "{changes:?}");
    // What was told is those changes, then off when the pause stopped the source (unless the
    // last packet sent was already not voice).
    assert!(told.starts_with(&changes), "told {told:?}, packets {changes:?}");
    assert_eq!(told.last(), Some(&false), "{told:?}");
    assert!(told.windows(2).all(|pair| pair[0] != pair[1]), "{told:?}");
}

#[test]
fn paused_it_sends_nothing_and_resumed_its_timestamps_step_over_the_pause() {
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(600);
    lo.mic.set_paused(true).unwrap();
    let paused_at = Instant::now();
    wait(100);
    let before = lo.got().len();
    assert!(lo.stats(|s| s.paused).paused);
    wait(600);
    assert_eq!(lo.got().len(), before, "packets while paused");
    lo.mic.set_paused(false).unwrap();
    let resumed_at = Instant::now();
    wait(600);
    let got = lo.got();
    assert!(got.len() > before + 20, "{} then {}", before, got.len());
    let (last, first) = (&got[before - 1], &got[before]);
    // One sequence number on; the timestamp by the time between, give or take a few frames.
    assert_eq!(first.seq, last.seq + 1);
    let step = first.timestamp.wrapping_sub(last.timestamp) as f64 / 48.0;
    let paused_ms = (resumed_at - paused_at).as_secs_f64() * 1000.0;
    assert!(step > paused_ms - 80.0 && step < paused_ms + 120.0, "{step} ms over a pause of {paused_ms} ms");
    assert!(first.marker && first.voice == Some(true));
    // A steady tone: every packet after the resume steps by one frame.
    assert!(steps(&got[before..]).iter().all(|(_, step)| *step == 960));
    lo.stats(|s| !s.paused);
    lo.close();
}

#[test]
fn sealed_it_opens_in_a_receiving_session_through_a_relay_and_a_key_change() {
    let mut lo = Loopback::open(Some(speech_e2ee(1, KEY)), MicOpus::SPEECH, true);
    lo.mic.start(beeps()).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(1_500);
    // Sealed on the wire: no packet is the bare Opus it was.
    assert!(lo.got().iter().all(|p| p.payload.len() > 2));
    let (recv, recv_events, packets) = lo.recv.as_ref().unwrap();
    let first: Vec<crate::ReceivedAudio> = packets.try_iter().collect();
    assert!(first.len() > 30, "{}", first.len());
    // Opened: Opus again, the level and voice flag as sent.
    let mut decoder = OpusDecoder::new();
    assert!(first.iter().all(|p| decoder.decode(&p.data).is_ok()));
    assert!(first.iter().any(|p| p.data.len() <= 2));
    assert!(first.iter().all(|p| p.audio_level.is_some()));
    assert!(first.iter().any(|p| p.audio_level.is_some_and(|l| l.voice && l.dbov == -9)));

    // A key change: the receiver has both, the microphone moves to the new; then the old goes and
    // the packets still open.
    recv.set_key(SENDER, 1, 2, NEXT_KEY).unwrap();
    wait(50);
    lo.mic.set_key(1, 2, NEXT_KEY).unwrap();
    wait(300);
    recv.remove_key(SENDER, 1).unwrap();
    let _ = packets.try_iter().count();
    wait(1_200);
    let after: Vec<crate::ReceivedAudio> = packets.try_iter().collect();
    assert!(after.len() > 25, "{}", after.len());
    assert!(after.iter().all(|p| decoder.decode(&p.data).is_ok()));
    // Nothing failed to open but what the removed key's last packets may have been.
    let stats = loop {
        match recv_events.recv_timeout(Duration::from_secs(3)).unwrap() {
            RecvEvent::Stats(stats) if stats.sinks.first().is_some_and(|s| s.packets > 60) => break stats,
            _ => {}
        }
    };
    let drops = &stats.sinks[0].decrypt_drops;
    assert_eq!(drops.total(), drops.no_key, "{drops:?}");
    assert!(drops.no_key <= 2, "{drops:?}");
    lo.close();
}

#[test]
fn sealed_its_counter_never_repeats_or_goes_back_across_pauses_and_key_changes() {
    const THIRD_KEY: [u8; KEY_LEN] = [0x5c; KEY_LEN];
    let e2ee = speech_e2ee(1, KEY);
    let mut lo = Loopback::open(Some(e2ee.clone()), MicOpus::SPEECH, false);
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    // Sending before anything changes.
    lo.stats(|s| s.frames_sent > 10);
    // A pause and a resume under one key.
    lo.mic.set_paused(true).unwrap();
    wait(200);
    lo.mic.set_paused(false).unwrap();
    wait(400);
    // A key change while sending.
    lo.mic.set_key(1, 2, NEXT_KEY).unwrap();
    wait(400);
    // A key change while paused, then the resume.
    lo.mic.set_paused(true).unwrap();
    wait(200);
    lo.mic.set_key(1, 3, THIRD_KEY).unwrap();
    lo.mic.set_paused(false).unwrap();
    wait(400);
    let got = lo.got();
    lo.close();

    // Each packet opened on its own, so a repeat would open again rather than be refused as a
    // replay: what is checked is the counters themselves.
    let format = pylon_e2ee::Format::from_id(1).unwrap();
    let infos: Vec<(u64, pylon_e2ee::FrameInfo)> = got
        .iter()
        .map(|packet| {
            let mut decryptor = pylon_e2ee::Decryptor::new(1);
            decryptor.set_key(format, 1, &KEY);
            decryptor.set_key(format, 2, &NEXT_KEY);
            decryptor.set_key(format, 3, &THIRD_KEY);
            let (_, info) = decryptor.decrypt_with_info(Codec::Opus, &pylon_e2ee::Source::mic(), &packet.payload).expect("every packet opens");
            (packet.seq, info.expect("an Opus frame has a trailer"))
        })
        .collect();
    assert!(infos.len() > 50, "{}", infos.len());
    assert!(infos.iter().all(|(_, info)| info.kid == e2ee.kid));
    assert_eq!(infos[0].1.counter, e2ee.counter);
    // Never repeated nor back: strictly up, under each key and across them.
    assert!(infos.windows(2).all(|w| w[1].1.counter > w[0].1.counter), "{:?}", infos.iter().map(|(_, i)| (i.epoch, i.counter)).collect::<Vec<_>>());
    // And carried on: one up per packet sealed, whatever came between.
    for w in infos.windows(2) {
        let (seq_step, counter_step) = (w[1].0 - w[0].0, w[1].1.counter - w[0].1.counter);
        assert_eq!(u64::from(counter_step), seq_step, "{:?} then {:?}", w[0], w[1]);
    }
    // All three keys were used, in order, each from the packet after the last of the one before.
    let epochs: Vec<u8> = infos.iter().map(|(_, info)| info.epoch).collect();
    let mut changes: Vec<u8> = epochs.clone();
    changes.dedup();
    assert_eq!(changes, vec![1, 2, 3]);
    // The pauses are in there: two gaps in time with no packets, the numbering going straight on.
    let gaps = got.windows(2).filter(|w| w[1].at - w[0].at > Duration::from_millis(120)).count();
    assert!(gaps >= 2, "{gaps} gaps");
}

#[test]
fn in_the_clear_it_reaches_a_receiving_session_through_a_relay() {
    let mut lo = Loopback::open(None, MicOpus::HIFI, true);
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(2_000);
    let (_, _, packets) = lo.recv.as_ref().unwrap();
    let got: Vec<crate::ReceivedAudio> = packets.try_iter().collect();
    assert!(got.len() > 60, "{}", got.len());
    // Stereo music without DTX: a full packet every 20 ms, all voice.
    assert!(got.iter().all(|p| p.data.len() > 2 && p.audio_level.is_some_and(|l| l.voice)));
    assert!(got.windows(2).all(|w| w[1].extended_seq == w[0].extended_seq + 1 && w[1].timestamp.wrapping_sub(w[0].timestamp) == 960));
    // The TOC's stereo bit.
    assert!(got.iter().all(|p| p.data[0] & 0x04 != 0));
    lo.close();
}

#[test]
fn a_connected_session_blocks_between_its_packets() {
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(500);
    let window = Duration::from_secs(2);
    let before = lo.mic.passes.load(Ordering::Relaxed);
    std::thread::sleep(window);
    let per_second = (lo.mic.passes.load(Ordering::Relaxed) - before) as f64 / window.as_secs_f64();
    eprintln!("sending loop passes per second: {per_second:.0}");
    // 50 packets, their sends and str0m's timers; a loop that polled every 200 µs would make 5000.
    assert!(per_second < 400.0, "{per_second:.0} passes a second");
    lo.close();
}

#[test]
fn a_panic_on_the_sessions_thread_is_an_error_and_a_close() {
    let lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.send(Command::Panic).unwrap();
    let error = lo.event(|e| matches!(e, MicEvent::Error { .. }));
    assert!(matches!(&error, MicEvent::Error { message, fatal: true } if message.contains("a bug on the session's thread")), "{error:?}");
    assert_eq!(lo.events.recv_timeout(Duration::from_secs(2)).unwrap(), MicEvent::Closed(CloseReason::Error));
    lo.close();
}

/// A source that fails at once.
struct Failing;

impl AudioSource for Failing {
    fn run(&mut self, _sink: AudioFrameSink, control: &AudioControl) {
        control.fail("no microphone");
    }
}

#[test]
fn a_source_that_fails_ends_the_session() {
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(Box::new(Failing)).unwrap();
    let error = lo.event(|e| matches!(e, MicEvent::Error { .. }));
    assert!(matches!(&error, MicEvent::Error { message, fatal: true } if message.contains("no microphone")), "{error:?}");
    assert!(lo.mic.start(beeps()).is_err());
    let events = lo.close();
    assert!(events.contains(&MicEvent::Closed(CloseReason::Error)), "{events:?}");
}

#[test]
fn dropping_the_session_closes_it_and_its_source() {
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(beeps()).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(200);
    let passes = lo.mic.passes.clone();
    let started = Instant::now();
    lo.mic.close();
    assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
    let at = passes.load(Ordering::Relaxed);
    wait(100);
    assert_eq!(passes.load(Ordering::Relaxed), at);
    lo.close();
}

impl Loopback {
    /// The outcome of the next ICE restart that ends, and how long after `since` it came.
    fn restart_outcome(&self, since: Instant) -> (IceRestartOutcome, Duration) {
        match self.event(|e| matches!(e, MicEvent::IceRestart(_))) {
            MicEvent::IceRestart(outcome) => (outcome, since.elapsed()),
            _ => unreachable!(),
        }
    }
}

#[test]
fn a_cut_path_carries_the_microphone_again_after_an_ice_restart_its_numbering_srtp_and_counter_going_on() {
    restart::TEST_TIMING.set(Some(restart::QUICK_STUN));
    let e2ee = speech_e2ee(1, KEY);
    let mut lo = Loopback::open(Some(e2ee.clone()), MicOpus::SPEECH, true);
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    lo.stats(|s| s.frames_sent > 10);

    let cut_at = lo.cut_path();
    lo.event(|e| *e == MicEvent::IceState(IceState::Disconnected));
    let mended_at = lo.mend_path();
    let ice = lo.restart_node();
    let asked = Instant::now();
    lo.mic.restart_ice(&ice, crate::ICE_RESTART_LIMIT).unwrap();
    let (outcome, took) = lo.restart_outcome(asked);
    assert_eq!(outcome, IceRestartOutcome::Connected);
    assert!(took < Duration::from_secs(1), "{took:?}");
    wait(500);
    let got = lo.got();
    let relayed: Vec<crate::ReceivedAudio> = lo.recv.as_ref().unwrap().2.try_iter().collect();
    let events = lo.close();

    // Before the cut and after it, every packet opened in the same SRTP context of the producer's
    // side; the numbering went straight on through the packets the cut lost.
    // The microphone sends all the while, so its next packet may get through once the path is
    // mended, before the restart is asked for.
    let before: Vec<&Got> = got.iter().filter(|p| p.at <= cut_at).collect();
    let after: Vec<&Got> = got.iter().filter(|p| p.at >= mended_at).collect();
    assert_eq!(before.len() + after.len(), got.len(), "nothing came while the path was cut");
    let restarted = after.iter().filter(|p| p.at >= asked).count();
    assert!(before.len() > 10 && restarted > 10, "{} {restarted}", before.len());
    assert!(got.windows(2).all(|w| w[1].seq > w[0].seq));
    let gap = after[0].seq - before.last().unwrap().seq;
    assert!(gap > 10, "{gap} packets lost to the cut");
    // What the cut held up is not sent in a burst after it: the packets after the mend come at
    // the microphone's pace.
    let burst = after.windows(2).filter(|w| w[1].at - w[0].at < Duration::from_millis(5)).count();
    assert!(burst <= 3, "{burst} packets came within 5 ms of the one before");
    // The frame counter went on with them: one up per packet, across the gap too.
    let format = pylon_e2ee::Format::from_id(1).unwrap();
    let counters: Vec<(u64, u32)> = got
        .iter()
        .map(|packet| {
            let mut decryptor = pylon_e2ee::Decryptor::new(1);
            decryptor.set_key(format, 1, &KEY);
            let (_, info) = decryptor.decrypt_with_info(Codec::Opus, &pylon_e2ee::Source::mic(), &packet.payload).expect("every packet opens");
            (packet.seq, info.expect("an Opus frame has a trailer").counter)
        })
        .collect();
    for w in counters.windows(2) {
        assert_eq!(u64::from(w[1].1 - w[0].1), w[1].0 - w[0].0, "{:?} then {:?}", w[0], w[1]);
    }
    // A listener behind the node opens what came after the cut, its replay window untouched.
    let after_seqs: Vec<u64> = after.iter().map(|p| p.seq).collect();
    assert!(relayed.iter().filter(|p| after_seqs.contains(&p.extended_seq)).count() > 10, "{}", relayed.len());
    // DTLS never began again, and nothing failed.
    let connects = events.iter().filter(|e| **e == MicEvent::Connected).count();
    assert_eq!(connects, 0, "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, MicEvent::Error { .. })), "{events:?}");
}

#[test]
fn a_restart_with_credentials_the_node_does_not_have_fails_at_its_limit_and_one_while_connected_is_harmless() {
    // The voice timing gives a pair that is never answered up after 3 s, beyond the limit asked for.
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    lo.stats(|s| s.frames_sent > 10);

    let right = lo.restart_node();
    let wrong = json!({ "usernameFragment": "notthenodes", "password": "notthenodespasswordnotthenodes", "iceLite": true });
    let asked = Instant::now();
    lo.mic.restart_ice(&wrong, Duration::from_millis(1_500)).unwrap();
    let (outcome, took) = lo.restart_outcome(asked);
    assert_eq!(outcome, IceRestartOutcome::Failed { reason: "not connected within 1500 ms".into() });
    assert!(took >= Duration::from_millis(1_500) && took < Duration::from_millis(1_800), "{took:?}");
    let asked = Instant::now();
    lo.mic.restart_ice(&right, crate::ICE_RESTART_LIMIT).unwrap();
    assert_eq!(lo.restart_outcome(asked).0, IceRestartOutcome::Connected);

    // Once more while connected: the packets go on as they were.
    let ice = lo.restart_node();
    let asked = Instant::now();
    lo.mic.restart_ice(&ice, crate::ICE_RESTART_LIMIT).unwrap();
    assert_eq!(lo.restart_outcome(asked).0, IceRestartOutcome::Connected);
    let from = Instant::now();
    wait(600);
    let got = lo.got();
    let events = lo.close();
    let since: Vec<&Got> = got.iter().filter(|p| p.at >= from).collect();
    // 600 ms of 20 ms packets.
    assert!(since.len() >= 25, "{}", since.len());
    assert!(got.windows(2).all(|w| w[1].seq > w[0].seq));
    assert!(!events.iter().any(|e| matches!(e, MicEvent::Connected | MicEvent::Error { .. })), "{events:?}");
}

/// A PCM source run by one microphone session after another, as a client that keeps its captured
/// device open across voice sessions holds it: each session's source thread locks it for as long
/// as it runs it.
#[derive(Clone)]
struct SharedPcm(Arc<Mutex<crate::audio::PcmAudioSource>>);

impl AudioSource for SharedPcm {
    fn run(&mut self, sink: AudioFrameSink, control: &AudioControl) {
        let mut source = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        source.run(sink, control);
    }
}

/// Pushes 10 ms blocks of a 440 Hz sine of `amplitude` in real time for `ms`, as a capture's
/// thread does: how many the queue took and how many it dropped for want of a running source.
fn feed(producer: &mut crate::audio::PcmProducer, amplitude: f32, ms: u64) -> (usize, usize) {
    let block = crate::audio::PCM_BLOCK_FRAMES;
    let start = Instant::now();
    let (mut taken, mut idle) = (0, 0);
    for n in 0..(ms / 10) as usize {
        let due = start + Duration::from_millis(10 * n as u64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let samples: Vec<f32> = (0..block).map(|i| amplitude * (std::f32::consts::TAU * 440.0 * (n * block + i) as f32 / 48_000.0).sin()).collect();
        match producer.push(&samples, due, false) {
            Ok(()) => taken += 1,
            Err(crate::audio::PcmPushError::Idle) => idle += 1,
            Err(_) => {}
        }
    }
    (taken, idle)
}

#[test]
fn a_shared_pcm_source_feeds_the_next_session_after_one_closes_and_what_came_between_is_never_sent() {
    let (mut producer, source) = crate::audio::pcm_queue(1, 16).unwrap();
    let shared = SharedPcm(Arc::new(Mutex::new(source)));

    // The first session: a quiet sine, sent.
    let mut first = Loopback::open(None, MicOpus::SPEECH, false);
    first.mic.start(Box::new(shared.clone())).unwrap();
    first.event(|e| *e == MicEvent::Connected);
    wait(100);
    let (taken, _) = feed(&mut producer, 0.05, 500);
    assert!(taken >= 45, "{taken}");
    wait(100);
    let sent_first = first.got();
    first.close();
    assert!(sent_first.len() >= 20, "{}", sent_first.len());

    // No session: a loud sine, which the queue drops as it comes.
    let (taken, idle) = feed(&mut producer, 0.9, 300);
    assert_eq!((taken, idle), (0, 30));

    // The second session takes the same source: the quiet sine again, sent; nothing loud.
    let mut second = Loopback::open(None, MicOpus::SPEECH, false);
    second.mic.start(Box::new(shared.clone())).unwrap();
    second.event(|e| *e == MicEvent::Connected);
    wait(100);
    let (taken, _) = feed(&mut producer, 0.05, 500);
    assert!(taken >= 45, "{taken}");
    wait(100);
    let sent_second = second.got();
    let events = second.close();
    assert!(sent_second.len() >= 20, "{}", sent_second.len());
    // A 0.05 sine is about -29 dBov, a 0.9 one about -4.
    let levels: Vec<i8> = sent_second.iter().filter_map(|p| p.level).collect();
    assert!(levels.len() == sent_second.len() && levels.iter().all(|l| *l <= -20), "{levels:?}");
    assert!(!events.iter().any(|e| matches!(e, MicEvent::Error { .. })), "{events:?}");
    assert_eq!(producer.counts().dropped_full, 0);
}

#[test]
fn a_dead_send_path_is_found_dead_within_the_voice_timing_while_the_microphone_sends() {
    use crate::restart::VOICE_STUN;
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    lo.stats(|s| s.frames_sent > 10);
    let cut = lo.cut_path();
    // Its own packets going out tell it nothing: only the checks' answers do.
    let deadline = cut + Duration::from_secs(8);
    loop {
        match lo.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(MicEvent::IceState(IceState::Disconnected)) => break,
            Ok(MicEvent::Closed(reason)) => panic!("closed: {reason:?}"),
            Ok(_) => {}
            Err(error) => panic!("not found dead: {error}"),
        }
    }
    let took = cut.elapsed();
    eprintln!("found dead {} ms after the cut", took.as_millis());
    assert!(took + Duration::from_millis(100) >= VOICE_STUN.gives_up_after(), "{took:?}");
    assert!(took <= VOICE_STUN.gives_up_after() + VOICE_STUN.keepalive() + Duration::from_millis(300), "{took:?}");
    lo.close();
}

#[test]
fn prepare_opus_switches_speech_to_hifi_on_same_transport_with_fresh_ssrc_and_mid() {
    let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
    let initial_ssrc = lo.opened.rtp_parameters["encodings"][0]["ssrc"].as_u64().unwrap();
    let initial_mid = lo.opened.rtp_parameters["mid"].as_str().unwrap().to_string();
    lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.event(|e| *e == MicEvent::Connected);
    wait(120);

    let hifi_rtp = lo.mic.prepare_opus(MicOpus::HIFI).unwrap();
    let hifi_ssrc = hifi_rtp["encodings"][0]["ssrc"].as_u64().unwrap();
    let hifi_mid = hifi_rtp["mid"].as_str().unwrap();
    assert_ne!(hifi_ssrc, initial_ssrc, "replacement source must use a fresh SSRC");
    assert_ne!(hifi_mid, initial_mid, "replacement source must use a fresh mid");
    let fmtp = &hifi_rtp["codecs"][0]["parameters"];
    assert_eq!(fmtp["sprop-stereo"], 1);
    assert_eq!(fmtp["usedtx"], 0);
    assert_eq!(hifi_rtp["encodings"][0]["maxBitrate"], 128_000);

    lo.mic.replace_source(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
    lo.close();
}

/// A source given before the transport connects must not be dropped when the session is paused
/// and resumed before connecting completes.
#[test]
fn source_given_before_transport_connects_survives_pause() {
    for paused_before_connecting in [false, true] {
        let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
        lo.cut_path();
        lo.mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
        wait(100);
        if paused_before_connecting {
            lo.mic.set_paused(true).unwrap();
            wait(100);
        }
        lo.mend_path();
        lo.event(|e| *e == MicEvent::Connected);
        if paused_before_connecting {
            lo.mic.set_paused(false).unwrap();
        }
        wait(1_500);
        let (got, stats) = (lo.got().len(), lo.stats(|_| true));
        let events: Vec<_> = lo.close().into_iter().filter(|e| !matches!(e, MicEvent::Stats(_))).collect();
        assert!(
            got > 40,
            "paused_before_connecting={paused_before_connecting}: {got} packets in 1.5 s (paused={}, encoded={}, sent={}, events={events:?})",
            stats.paused,
            stats.frames_encoded,
            stats.frames_sent,
        );
    }
}

/// A source that takes 300 ms to exit after stop is requested.
struct SlowToEnd(Arc<AtomicBool>);
impl AudioSource for SlowToEnd {
    fn run(&mut self, _sink: AudioFrameSink, control: &AudioControl) {
        while !control.stopped() {
            wait(1);
        }
        wait(300);
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Closing a session while paused must still join the stopped source's thread before returning.
#[test]
fn close_while_paused_waits_for_source_thread() {
    for pause in [false, true] {
        let ended = Arc::new(AtomicBool::new(false));
        let mut lo = Loopback::open(None, MicOpus::SPEECH, false);
        lo.mic.start(Box::new(SlowToEnd(ended.clone()))).unwrap();
        lo.event(|e| *e == MicEvent::Connected);
        wait(100);
        if pause {
            lo.mic.set_paused(true).unwrap();
            wait(50);
        }
        lo.close();
        assert!(ended.load(Ordering::Relaxed), "source thread had not finished on close (paused={pause})");
    }
}
