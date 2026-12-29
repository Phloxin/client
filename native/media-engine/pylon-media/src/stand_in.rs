//! A stand-in for the node on loopback, for the tests of this crate and, with the feature
//! `stand-in`, of those built on it: a transport the engine connects to, whose media can be put
//! together and opened as a viewer would.

use std::{
    net::{SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use str0m::{
    Candidate, Event as RtcEvent, Input, Output, Rtc,
    config::Fingerprint,
    ice::IceCreds,
    media::MediaKind,
    net::{Protocol, Receive},
    rtp::{Extension, ExtensionMap},
};

use crate::{
    VideoCodec,
    engine::{add_codec, add_opus},
    wire::{AUDIO_MID, AudioWire, Wire},
};

/// Something to do on the stand-in's thread.
pub(crate) type Act = Box<dyn FnOnce(&mut Rtc) + Send>;

/// The stand-in with its transport. Dropping it ends it, which its peer finds out by silence.
pub struct StandInNode {
    waiting: Option<(Rtc, UdpSocket)>,
    transport: Value,
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    thread: Option<(JoinHandle<()>, Sender<Act>)>,
}

impl StandInNode {
    /// A transport of a node whose router has the capabilities `router`.
    pub fn new(router: &Value) -> StandInNode {
        let (rtc, socket, transport) = loopback_node(router);
        StandInNode { waiting: Some((rtc, socket)), transport, seen: Arc::default(), stop: Arc::default(), thread: None }
    }

    /// Its parameters, as the node sends them in `Transport`.
    pub fn transport(&self) -> &Value {
        &self.transport
    }

    /// `ConnectTransport` with the peer's DTLS parameters. Once.
    pub fn connect(&mut self, dtls_parameters: &Value) {
        let (mut rtc, socket) = self.waiting.take().expect("connected before");
        let fingerprint = dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
        let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        {
            let mut api = rtc.direct_api();
            api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
            api.start_dtls(false).unwrap();
        }
        let (acts, act_rx) = mpsc::channel();
        let (seen, stop) = (self.seen.clone(), self.stop.clone());
        let thread = std::thread::spawn(move || run_node(rtc, socket, act_rx, &seen, &AtomicBool::new(false), &stop));
        self.thread = Some((thread, acts));
    }

    /// What came so far.
    pub fn seen(&self) -> Seen {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for StandInNode {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some((thread, _acts)) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens a sealed H264 frame of the stream keyed `stream_key`, sent under `key`: the frame, its kid
/// and its counter. `None` when it does not open.
pub fn open_stream_frame(epoch: u8, key: &[u8; crate::KEY_LEN], stream_key: &str, sealed: &[u8]) -> Option<(Vec<u8>, u8, u32)> {
    let mut decryptor = pylon_e2ee::Decryptor::new(1);
    decryptor.set_key(pylon_e2ee::Format::from_id(1)?, epoch, key);
    let binding = pylon_e2ee::Source::stream(stream_key)?;
    let (plain, info) = decryptor.decrypt_with_info(pylon_e2ee::Codec::H264, &binding, sealed).ok()?;
    let info = info?;
    Some((plain, info.kid, info.counter))
}

/// A stand-in for the node on loopback: an ICE-lite str0m in RTP mode with the router's two
/// H264 entries and the media of mids 0 and 1, and with its Opus, if it has one, the audio's
/// mid. The DTLS server. Its transport parameters as the node sends them.
pub(crate) fn loopback_node(caps: &Value) -> (Rtc, UdpSocket, Value) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let wires: Vec<Wire> = [VideoCodec::H264, VideoCodec::H264High].into_iter().filter_map(|codec| Wire::from_router_capabilities(caps, codec).ok()).collect();
    let mut exts = ExtensionMap::empty();
    exts.set(wires[0].mid_id, Extension::RtpMid);
    exts.set(wires[0].abs_send_time_id, Extension::AbsoluteSendTime);
    exts.set(wires[0].twcc_id, Extension::TransportSequenceNumber);
    for (id, extension) in [(wires[0].rid_id, Extension::RtpStreamId), (wires[0].repaired_rid_id, Extension::RepairedRtpStreamId)] {
        if let Some(id) = id {
            exts.set(id, extension);
        }
    }
    let mut config = Rtc::builder()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .set_rtp_mode(true)
        .set_ice_lite(true)
        .clear_codecs()
        .set_extension_map(exts);
    for wire in &wires {
        add_codec(config.codec_config(), wire);
    }
    let audio = AudioWire::from_router_capabilities(caps, 128_000, 20).ok();
    if let Some(audio) = &audio {
        add_opus(config.codec_config(), audio.pt);
    }
    let mut rtc = config.build(Instant::now());
    rtc.add_local_candidate(Candidate::host(address, "udp").unwrap());
    let (credentials, fingerprint) = {
        let mut api = rtc.direct_api();
        api.set_ice_controlling(false);
        for mid in ["0", "1"] {
            api.declare_media(mid.into(), MediaKind::Video);
        }
        if audio.is_some() {
            api.declare_media(AUDIO_MID.into(), MediaKind::Audio);
        }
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

/// A stand-in's socket, read as the sessions read theirs: a read waits until the socket is
/// readable, then reads without blocking. Not a read with a timeout: on Windows a receive that
/// times out can lose the datagram that arrives at that moment.
pub(crate) struct StandInSocket {
    readable: crate::wait::RecvWait,
    /// Nothing wakes a stand-in early; kept so that the other end of the wait stays open.
    _wake: crate::wait::Wake,
    socket: UdpSocket,
}

impl StandInSocket {
    /// How long a read waits for a datagram.
    const WAIT: Duration = Duration::from_millis(1);

    pub(crate) fn new(socket: UdpSocket) -> StandInSocket {
        socket.set_nonblocking(true).unwrap();
        let (readable, wake) = crate::wait::RecvWait::new(&socket).unwrap();
        StandInSocket { readable, _wake: wake, socket }
    }

    /// The datagram waiting, or the first that comes within `WAIT`.
    pub(crate) fn recv_from(&self, buffer: &mut [u8]) -> std::io::Result<(usize, SocketAddr)> {
        match self.socket.recv_from(buffer) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                self.readable.wait(&self.socket, Instant::now() + Self::WAIT);
                self.socket.recv_from(buffer)
            }
            read => read,
        }
    }

    pub(crate) fn send_to(&self, data: &[u8], to: SocketAddr) -> std::io::Result<usize> {
        self.socket.send_to(data, to)
    }

    pub(crate) fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }
}

/// The sender's ufrag in a STUN binding request's USERNAME (`receiver:sender`).
pub(crate) fn stun_remote_ufrag(packet: &[u8]) -> Option<String> {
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

/// One media packet as the stand-in's str0m hands it on: once each, a resent one as the
/// packet it repeats.
#[derive(Clone, Debug)]
pub struct Got {
    pub pt: u8,
    pub ssrc: u32,
    pub mid: Option<String>,
    pub rid: Option<String>,
    pub seq: u64,
    pub timestamp: u32,
    pub marker: bool,
    pub payload: Vec<u8>,
}

#[derive(Clone, Default)]
pub struct Seen {
    pub got: Vec<Got>,
    /// When each RTP datagram came off the socket, padding and resends too, and its SSRC.
    pub wire: Vec<(Instant, u32)>,
}

impl Seen {
    /// The packets of `ssrc` in sequence order.
    pub(crate) fn of(&self, ssrc: u32) -> Vec<&Got> {
        let mut packets: Vec<&Got> = self.got.iter().filter(|p| p.ssrc == ssrc).collect();
        packets.sort_by_key(|p| p.seq);
        packets
    }

    /// How many frames' last packets came of `ssrc`.
    pub fn ends(&self, ssrc: u32) -> usize {
        self.got.iter().filter(|p| p.ssrc == ssrc && p.marker).count()
    }

    /// Whether no sequence number is missing between the first of `ssrc` and the last.
    pub fn unbroken(&self, ssrc: u32) -> bool {
        self.of(ssrc).windows(2).all(|w| w[1].seq == w[0].seq + 1)
    }

    /// The frames of `ssrc` that came whole, each put together to an Annex-B access unit.
    pub fn frames(&self, ssrc: u32) -> Vec<Whole> {
        const START: [u8; 4] = [0, 0, 0, 1];
        let mut frames = Vec::new();
        let mut data = Vec::new();
        // Whether every packet of the frame so far came: true at the very first packet,
        // which the engine starts a stream with.
        let mut whole = true;
        let mut last: Option<u64> = None;
        for packet in self.of(ssrc) {
            if last.is_some_and(|last| packet.seq != last + 1) {
                whole = false;
            }
            last = Some(packet.seq);
            let payload = &packet.payload[..];
            match payload[0] & 0x1f {
                24 => {
                    let mut at = 1;
                    while at + 2 <= payload.len() {
                        let len = usize::from(u16::from_be_bytes([payload[at], payload[at + 1]]));
                        data.extend_from_slice(&START);
                        data.extend_from_slice(&payload[at + 2..at + 2 + len]);
                        at += 2 + len;
                    }
                }
                28 => {
                    if payload[1] & 0x80 != 0 {
                        data.extend_from_slice(&START);
                        data.push(payload[0] & 0xe0 | payload[1] & 0x1f);
                    }
                    data.extend_from_slice(&payload[2..]);
                }
                _ => {
                    data.extend_from_slice(&START);
                    data.extend_from_slice(payload);
                }
            }
            if packet.marker {
                let data = std::mem::take(&mut data);
                if std::mem::replace(&mut whole, true) {
                    frames.push(Whole { seq: packet.seq, timestamp: packet.timestamp, data });
                }
            }
        }
        frames
    }

    /// The SSRCs media came on so far, in the order of their first packets. Not those of resends
    /// and probes.
    pub fn ssrcs(&self) -> Vec<u32> {
        let mut ssrcs = Vec::new();
        for packet in &self.got {
            if !ssrcs.contains(&packet.ssrc) {
                ssrcs.push(packet.ssrc);
            }
        }
        ssrcs
    }
}

/// One frame put together: its last packet's sequence number, its timestamp, its bytes.
pub struct Whole {
    pub seq: u64,
    pub timestamp: u32,
    pub data: Vec<u8>,
}

pub(crate) fn run_node(mut rtc: Rtc, socket: UdpSocket, acts: Receiver<Act>, seen: &Mutex<Seen>, cut: &AtomicBool, stop: &AtomicBool) {
    let socket = StandInSocket::new(socket);
    let local = socket.local_addr().unwrap();
    let mut buffer = vec![0u8; 2000];
    let mut told = false;
    while !stop.load(Ordering::Relaxed) {
        for act in acts.try_iter() {
            act(&mut rtc);
        }
        let cut = cut.load(Ordering::Relaxed);
        let timeout = loop {
            match rtc.poll_output().unwrap() {
                Output::Timeout(at) => break at,
                Output::Transmit(transmit) if !cut => {
                    let _ = socket.send_to(&transmit.contents, transmit.destination);
                }
                Output::Event(RtcEvent::RtpPacket(packet)) => seen.lock().unwrap().got.push(Got {
                    pt: *packet.header.payload_type,
                    ssrc: *packet.header.ssrc,
                    mid: packet.header.ext_vals.mid.map(|mid| mid.to_string()),
                    rid: packet.header.ext_vals.rid.map(|rid| rid.to_string()),
                    seq: *packet.seq_no,
                    timestamp: packet.header.timestamp,
                    marker: packet.header.marker,
                    payload: packet.payload.to_vec(),
                }),
                _ => {}
            }
        };
        if let Ok((len, source)) = socket.recv_from(&mut buffer)
            && !cut
        {
            let data = &buffer[..len];
            if !told && let Some(ufrag) = stun_remote_ufrag(data) {
                rtc.direct_api().set_remote_ice_credentials(IceCreds { ufrag, pass: String::new() });
                told = true;
            }
            if len >= 12 && (128..192).contains(&data[0]) && !(192..=223).contains(&data[1]) {
                let ssrc = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                seen.lock().unwrap().wire.push((Instant::now(), ssrc));
            }
            if let Ok(receive) = Receive::new(Protocol::Udp, source, local, data) {
                rtc.handle_input(Input::Receive(Instant::now(), receive)).unwrap();
            }
        }
        let now = Instant::now();
        if timeout <= now {
            rtc.handle_input(Input::Timeout(now)).unwrap();
        }
    }
}
