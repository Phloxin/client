// The sidecar's received pictures on this machine's GPU, end to end, outside the gate: the real
// binary driven by its JSON lines, a stand-in for the node (str0m, ICE-lite and the DTLS server)
// that sends a checked-in H264 clip sealed as a stream, and a stand-in for the window that listens
// on the frame channel, counts each picture with its descriptors and releases it. A peer's tone,
// relayed and sealed as the stream's sound, plays on the sidecar's test output: nothing is
// audible. Every wait has a deadline.
//
//   video_host_run <pylon-media-host binary> <directory for its log>
//
// It prints one JSON line per stage with what it saw, and exits 1 when a stage did not hold.

fn main() {
    #[cfg(all(target_os = "linux", feature = "video"))]
    run::main();
    #[cfg(not(all(target_os = "linux", feature = "video")))]
    eprintln!("video_host_run: Linux, with the video feature");
}

#[cfg(all(target_os = "linux", feature = "video"))]
mod run {
    use std::{
        io::{BufRead, BufReader, Write},
        net::UdpSocket,
        os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        process::{Child, ChildStdin, Command, Stdio},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
            mpsc::{self, Receiver, Sender},
        },
        time::{Duration, Instant},
    };

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use pylon_e2ee::{Codec, Encryptor, Format, Source};
    use pylon_media::{MicOpus, MicParams, MicSession, audio::ToneAudioSource, h264};
    use serde_json::{Value, json};
    use str0m::{
        Candidate, Event as RtcEvent, Input, Output, Rtc,
        config::Fingerprint,
        format::{Codec as RtpCodec, FormatParams},
        ice::IceCreds,
        media::{Frequency, MediaKind},
        net::{Protocol, Receive},
        rtp::{Extension, ExtensionMap, RtpPacket, RtpWrite, SeqNo, Ssrc},
    };

    const PEER: u64 = 1_204_998_712_233_918_464;
    const PEER_KEY: [u8; 16] = [0x71; 16];
    const OUR_KEY: [u8; 16] = [0x5a; 16];
    const STREAM_KEY: &str = "1204998712233918464:3:screen";
    /// The node's router: Opus 100, H264 Baseline 105 with RTX 106.
    const PT_OPUS: u8 = 100;
    const PT_H264: u8 = 105;
    const PT_RTX: u8 = 106;
    /// The node's consumers of the stream's picture and of its sound.
    const VIDEO: (&str, u32, u32) = ("0", 294_591_491, 294_591_492);
    const SOUND: (&str, u32) = ("1", 652_964_946);
    const CLIP: &str = "h264-constrained-baseline-320x180.h264";

    fn testdata(path: &str) -> String {
        format!("{}/../pylon-media/testdata/{path}", env!("CARGO_MANIFEST_DIR"))
    }

    fn node_json(name: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(testdata(&format!("node/{name}"))).unwrap()).unwrap()
    }

    // ─── The sidecar ─────────────────────────────────────────────

    struct Sidecar {
        child: Child,
        stdin: ChildStdin,
        lines: Receiver<Value>,
        seen: Vec<Value>,
    }

    impl Sidecar {
        fn start(binary: &str, log: &str) -> Sidecar {
            let stderr = std::fs::File::create(log).unwrap();
            let mut child = Command::new(binary)
                .arg("--test-hooks")
                .env("PYLON_MEDIA_LOG", "info,pylon_media=info")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(stderr)
                .spawn()
                .unwrap();
            let (tx, lines) = mpsc::channel();
            let out = child.stdout.take().unwrap();
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines() {
                    let Ok(line) = line else { return };
                    if let Ok(value) = serde_json::from_str::<Value>(&line) {
                        let _ = tx.send(value);
                    }
                }
            });
            let stdin = child.stdin.take().unwrap();
            Sidecar { child, stdin, lines, seen: Vec::new() }
        }

        fn pid(&self) -> u32 {
            self.child.id()
        }

        fn send(&mut self, request: Value) {
            writeln!(self.stdin, "{request}").unwrap();
            self.stdin.flush().unwrap();
        }

        /// The next message that `wanted` takes, within `ms`; every other message is kept.
        fn next_where(&mut self, ms: u64, wanted: impl Fn(&Value) -> bool) -> Option<Value> {
            let until = Instant::now() + Duration::from_millis(ms);
            loop {
                let left = until.saturating_duration_since(Instant::now());
                let value = self.lines.recv_timeout(left).ok()?;
                self.seen.push(value.clone());
                if wanted(&value) {
                    return Some(value);
                }
            }
        }

        fn next(&mut self, name: &str, ms: u64) -> Option<Value> {
            self.next_where(ms, |v| v.get(name).is_some()).map(|v| v[name].clone())
        }

        /// The first `stats` written from now on: those waiting are read past.
        fn stats(&mut self, ms: u64) -> Option<Value> {
            while let Ok(value) = self.lines.try_recv() {
                self.seen.push(value);
            }
            self.next("stats", ms)
        }

        /// Messages of `name` among those seen so far.
        fn seen(&self, name: &str) -> Vec<Value> {
            self.seen.iter().filter_map(|v| v.get(name)).cloned().collect()
        }

        fn errors(&self) -> Vec<Value> {
            self.seen("error")
        }
    }

    impl Drop for Sidecar {
        fn drop(&mut self) {
            let _ = writeln!(self.stdin, "{}", json!({"close": {}}));
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until {
                if let Ok(Some(_)) = self.child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    // ─── The window's end of the frame channel ────────────────────

    #[derive(Clone, Debug)]
    struct Picture {
        sink: u64,
        frame: u64,
        timestamp_us: u64,
        width: u64,
        visible_height: u64,
        modifier: String,
        planes: usize,
        fds: usize,
        test: Option<Value>,
        at: Instant,
    }

    struct Window {
        name: String,
        pictures: Arc<Mutex<Vec<Picture>>>,
        stop: Arc<AtomicBool>,
        released: Arc<AtomicU64>,
    }

    impl Window {
        fn listen() -> Window {
            let name = format!("pylon-frames-run-{}", std::process::id());
            // SAFETY: a new socket bound to an abstract name and listened on, owned from here on.
            let listener = unsafe {
                let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
                assert!(fd >= 0);
                let socket = OwnedFd::from_raw_fd(fd);
                let mut address: libc::sockaddr_un = std::mem::zeroed();
                address.sun_family = libc::AF_UNIX as libc::sa_family_t;
                for (i, byte) in name.bytes().enumerate() {
                    address.sun_path[1 + i] = byte as libc::c_char;
                }
                let length = (size_of::<libc::sa_family_t>() + 1 + name.len()) as libc::socklen_t;
                assert_eq!(libc::bind(fd, (&address as *const libc::sockaddr_un).cast(), length), 0);
                assert_eq!(libc::listen(fd, 4), 0);
                socket
            };
            let pictures = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let released = Arc::new(AtomicU64::new(0));
            {
                let (pictures, stop, released) = (pictures.clone(), stop.clone(), released.clone());
                std::thread::spawn(move || {
                    // SAFETY: accept on a listening socket; the new descriptor is owned from here on.
                    let connection = unsafe {
                        let fd = libc::accept4(listener.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC);
                        assert!(fd >= 0);
                        OwnedFd::from_raw_fd(fd)
                    };
                    let mut timeout = libc::timeval { tv_sec: 0, tv_usec: 200_000 };
                    // SAFETY: a receive timeout on a live socket.
                    unsafe {
                        libc::setsockopt(connection.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&mut timeout as *mut libc::timeval).cast(), size_of::<libc::timeval>() as u32)
                    };
                    while !stop.load(Ordering::Relaxed) {
                        let Some((message, fds)) = receive(&connection) else { continue };
                        let Ok(value) = serde_json::from_slice::<Value>(&message) else { continue };
                        let p = &value["picture"];
                        let picture = Picture {
                            sink: p["sink"].as_u64().unwrap_or(0),
                            frame: p["frame"].as_u64().unwrap_or(0),
                            timestamp_us: p["timestamp_us"].as_u64().unwrap_or(0),
                            width: p["width"].as_u64().unwrap_or(0),
                            visible_height: p["visible"]["height"].as_u64().unwrap_or(0),
                            modifier: p["handle"]["modifier"].as_str().unwrap_or("").to_string(),
                            planes: p["handle"]["planes"].as_array().map_or(0, Vec::len),
                            fds: fds.len(),
                            test: p.get("test").cloned(),
                            at: Instant::now(),
                        };
                        // The window imports and is done: its descriptors close, the picture goes back.
                        drop(fds);
                        let release = json!({"release": {"frame": picture.frame}}).to_string();
                        // SAFETY: a plain send on a live socket.
                        unsafe { libc::send(connection.as_raw_fd(), release.as_ptr().cast(), release.len(), libc::MSG_NOSIGNAL) };
                        released.fetch_add(1, Ordering::Relaxed);
                        pictures.lock().unwrap().push(picture);
                    }
                });
            }
            Window { name, pictures, stop, released }
        }

        fn of(&self, sink: u64) -> Vec<Picture> {
            self.pictures.lock().unwrap().iter().filter(|p| p.sink == sink).cloned().collect()
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    /// One message and its descriptors, or `None` after the receive timeout.
    fn receive(socket: &OwnedFd) -> Option<(Vec<u8>, Vec<OwnedFd>)> {
        let mut buffer = vec![0u8; 4096];
        let mut control = [0u64; 8];
        let mut iov = libc::iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() };
        // SAFETY: the header points at live buffers; received descriptors are taken over once.
        unsafe {
            let mut header: libc::msghdr = std::mem::zeroed();
            header.msg_iov = &mut iov;
            header.msg_iovlen = 1;
            header.msg_control = control.as_mut_ptr().cast();
            header.msg_controllen = size_of_val(&control);
            let n = libc::recvmsg(socket.as_raw_fd(), &mut header, libc::MSG_CMSG_CLOEXEC);
            if n <= 0 {
                if n == 0 {
                    std::thread::sleep(Duration::from_millis(50));
                }
                return None;
            }
            buffer.truncate(n as usize);
            let mut fds = Vec::new();
            let mut cmsg = libc::CMSG_FIRSTHDR(&header);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let count = ((*cmsg).cmsg_len - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                    let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                    for i in 0..count {
                        fds.push(OwnedFd::from_raw_fd(*data.add(i)));
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&header, cmsg);
            }
            Some((buffer, fds))
        }
    }

    // ─── The stand-in for the node ───────────────────────────────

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
                return std::str::from_utf8(value).ok()?.split_once(':').map(|(_, sender)| sender.to_string());
            }
            at += 4 + len.div_ceil(4) * 4;
        }
        None
    }

    /// A stand-in transport: the router's Opus and H264 Baseline with its RTX, the router's ids.
    fn stand_in() -> (Rtc, UdpSocket, Value) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        let mut exts = ExtensionMap::empty();
        exts.set(1, Extension::RtpMid);
        exts.set(4, Extension::AbsoluteSendTime);
        exts.set(5, Extension::TransportSequenceNumber);
        exts.set(6, Extension::AudioLevel);
        let mut config = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_rtp_mode(true)
            .set_ice_lite(true)
            .clear_codecs()
            .set_extension_map(exts)
            .set_rtcp_report_interval_audio(Duration::from_secs(1))
            .set_stats_interval(Some(Duration::from_millis(500)));
        let opus = FormatParams { stereo: Some(true), use_inband_fec: Some(true), use_dtx: Some(false), ..Default::default() };
        config.codec_config().add_config(PT_OPUS.into(), None, RtpCodec::Opus, Frequency::FORTY_EIGHT_KHZ, Some(2), opus);
        config.codec_config().add_h264(PT_H264.into(), Some(PT_RTX.into()), true, 0x42_e0_1f);
        let mut rtc = config.build(Instant::now());
        rtc.add_local_candidate(Candidate::host(address, "udp").unwrap());
        let (credentials, fingerprint) = {
            let mut api = rtc.direct_api();
            api.set_ice_controlling(false);
            (api.local_ice_credentials(), api.local_dtls_fingerprint().clone())
        };
        let fingerprint = fingerprint.bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
        let transport = json!({
            "id": "stand-in",
            "ice_parameters": { "usernameFragment": credentials.ufrag, "password": credentials.pass, "iceLite": true },
            "ice_candidates": [{ "foundation": "udpcandidate", "priority": 1, "address": "127.0.0.1", "port": address.port(), "type": "host", "protocol": "udp" }],
            "dtls_parameters": { "role": "auto", "fingerprints": [{ "algorithm": "sha-256", "value": fingerprint }] },
        });
        socket.set_nonblocking(true).unwrap();
        (rtc, socket, transport)
    }

    fn accept(rtc: &mut Rtc, dtls_parameters: &Value) {
        let fingerprint = dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
        let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        let mut api = rtc.direct_api();
        api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
        api.start_dtls(false).unwrap();
    }

    struct Side {
        rtc: Rtc,
        socket: UdpSocket,
        told: bool,
    }

    impl Side {
        /// Polls, sends, reads; the packets that came, and the key frames asked for.
        fn step(&mut self, buffer: &mut [u8], got: &mut Vec<RtpPacket>) -> u64 {
            let mut plis = 0;
            loop {
                let timeout = loop {
                    match self.rtc.poll_output().unwrap() {
                        Output::Timeout(at) => break at,
                        Output::Transmit(transmit) => {
                            let _ = self.socket.send_to(&transmit.contents, transmit.destination);
                        }
                        Output::Event(RtcEvent::RtpPacket(packet)) => got.push(packet),
                        Output::Event(RtcEvent::KeyframeRequest(_)) => plis += 1,
                        Output::Event(_) => {}
                    }
                };
                let now = Instant::now();
                if timeout <= now {
                    let _ = self.rtc.handle_input(Input::Timeout(now));
                }
                let local = self.socket.local_addr().unwrap();
                let Ok((len, source)) = self.socket.recv_from(buffer) else {
                    return plis;
                };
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

    enum Do {
        /// One packet of the picture: sequence number, timestamp, marker, payload.
        Video(u64, u32, bool, Vec<u8>, Instant),
        /// Relay the peer's tone as the stream's sound, or stop.
        Sound(bool),
    }

    /// The node: the sidecar's receive transport and the peer's microphone, whose packets are
    /// sealed as the stream's sound and relayed. Shares the sealer with the pictures: one sender,
    /// one counter.
    struct Node {
        todo: Sender<Do>,
        stop: Arc<AtomicBool>,
        plis: Arc<AtomicU64>,
    }

    impl Node {
        fn start(receive: Side, send: Side, peer: Option<Side>, sealer: Arc<Mutex<Encryptor>>) -> Node {
            let (todo, jobs) = mpsc::channel::<Do>();
            let stop = Arc::new(AtomicBool::new(false));
            let plis = Arc::new(AtomicU64::new(0));
            {
                let (stop, plis) = (stop.clone(), plis.clone());
                std::thread::spawn(move || {
                    let (mut receive, mut send, mut peer) = (receive, send, peer);
                    let mut buffer = vec![0u8; 2000];
                    let mut relay = false;
                    let mut sound_seq: u64 = 1;
                    while !stop.load(Ordering::Relaxed) {
                        for job in jobs.try_iter() {
                            match job {
                                Do::Video(seq, timestamp, marker, payload, captured) => {
                                    let write = RtpWrite::new(PT_H264.into(), SeqNo::from(seq), timestamp, captured, payload).marker(marker).nackable(true);
                                    if let Some(stream) = receive.rtc.direct_api().stream_tx(&Ssrc::from(VIDEO.1)) {
                                        stream.write_rtp(write);
                                    }
                                }
                                Do::Sound(on) => relay = on,
                            }
                        }
                        let mut packets = Vec::new();
                        if let Some(peer) = peer.as_mut() {
                            peer.step(&mut buffer, &mut packets);
                        }
                        if relay {
                            let source = Source::stream_audio(STREAM_KEY).unwrap();
                            for packet in packets {
                                let Ok(sealed) = sealer.lock().unwrap().encrypt(Codec::Opus, &source, &packet.payload) else { continue };
                                let write = RtpWrite::new(PT_OPUS.into(), SeqNo::from(sound_seq), packet.header.timestamp, Instant::now(), sealed).marker(packet.header.marker).nackable(false);
                                sound_seq += 1;
                                if let Some(stream) = receive.rtc.direct_api().stream_tx(&Ssrc::from(SOUND.1)) {
                                    stream.write_rtp(write);
                                }
                            }
                        }
                        let mut ignored = Vec::new();
                        // What the sidecar's microphone sends is not looked at.
                        send.step(&mut buffer, &mut ignored);
                        plis.fetch_add(receive.step(&mut buffer, &mut ignored), Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                });
            }
            Node { todo, stop, plis }
        }
    }

    impl Drop for Node {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    /// The stream's pictures as the node forwards them: the clip's access units sealed as the
    /// stream, packetized, 3000 ticks a picture, sequence numbers going on.
    struct Clip {
        units: Vec<Vec<u8>>,
        sealer: Arc<Mutex<Encryptor>>,
        seq: u64,
        /// The RTP clock's start: a picture's timestamp follows the time it is sent, as a
        /// sender's capture clock does, also across the pauses between stages.
        epoch: Instant,
        /// How long before it is sent each picture was captured, as its sender report says.
        lag: Duration,
    }

    impl Clip {
        /// Sends `count` pictures of the clip from its picture `from`, at `fps`.
        fn send(&mut self, node: &Node, from: usize, count: usize, fps: u32) {
            let source = Source::stream(STREAM_KEY).unwrap();
            let pace = Duration::from_nanos(1_000_000_000 / u64::from(fps));
            let began = Instant::now();
            for n in 0..count {
                let unit = &self.units[(from + n) % self.units.len()];
                let sealed = self.sealer.lock().unwrap().encrypt(Codec::H264, &source, unit).unwrap();
                let payloads = h264::packetize(&sealed, h264::PAYLOAD_LIMIT);
                let captured = self.epoch.elapsed().saturating_sub(self.lag);
                let (last, timestamp) = (payloads.len() - 1, (captured.as_micros() as u64 * 9 / 100) as u32);
                for (i, payload) in payloads.into_iter().enumerate() {
                    node.todo.send(Do::Video(self.seq, timestamp, i == last, payload, Instant::now() - self.lag)).unwrap();
                    self.seq += 1;
                }
                let due = began + pace * (n as u32 + 1);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
        }
    }

    // ─── The run ─────────────────────────────────────────────────

    fn fds_of(pid: u32) -> usize {
        std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count()).unwrap_or(0)
    }

    fn rss_kb(pid: u32) -> u64 {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        status.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0)
    }

    fn video_row(stats: &Value, sink: u64) -> Option<Value> {
        stats["receive"]["video_sinks"].as_array()?.iter().find(|s| s["sink"] == sink).cloned()
    }

    fn audio_row(stats: &Value, sink: u64) -> Option<Value> {
        stats["receive"]["sinks"].as_array()?.iter().find(|s| s["sink"] == sink).cloned()
    }

    fn add_video(sink: u64) -> Value {
        json!({"add_video_sink": {"sink": sink, "client": PEER.to_string(), "kind": "stream", "stream_key": STREAM_KEY, "rtp_parameters": node_json("consumer_stream_h264.json")}})
    }

    /// The pictures are handed out once each and in order: their ids and times increase.
    fn in_order(pictures: &[Picture]) -> bool {
        pictures.windows(2).all(|w| w[1].frame > w[0].frame && w[1].timestamp_us > w[0].timestamp_us)
    }

    fn report(stage: &str, ok: bool, what: Value, failed: &mut Vec<String>) {
        println!("{}", json!({"stage": stage, "ok": ok, "saw": what}));
        if !ok {
            failed.push(stage.into());
        }
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        let (binary, dir) = (args.get(1).expect("the sidecar's binary"), args.get(2).expect("a directory for its log"));
        let mut failed = Vec::new();
        let mut sidecar = Sidecar::start(binary, &format!("{dir}/sidecar.log"));
        let pid = sidecar.pid();
        sidecar.send(json!({"hello": {"protocol": 1}}));
        let hello = sidecar.next("hello", 5_000).expect("hello");
        let h264 = hello["video"]["decode"].as_array().and_then(|d| d.iter().find(|c| c["codec"] == "H264").cloned());
        report("hello", hello["video"]["surfaces"] == true, json!({"video": hello["video"], "codecs": hello["codecs"]}), &mut failed);

        let window = Window::listen();
        sidecar.send(json!({"frame_channel": {"name": window.name}}));

        // The call, both its transports answered by the stand-in.
        let (mut send_rtc, send_socket, send_transport) = stand_in();
        let (mut receive_rtc, receive_socket, receive_transport) = stand_in();
        let settings = json!({"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "off", "gain_control": false, "gate": false, "gate_threshold": 15});
        let our = json!({"format": 1, "epoch": 5, "key": STANDARD.encode(OUR_KEY), "kid": 2, "counter": 1, "source": {"tag": 1}});
        sidecar.send(json!({"open_voice": {
            "router_rtp_capabilities": node_json("router_rtp_capabilities.json"),
            "send": {"transport": send_transport, "e2ee": our, "opus": "speech"},
            "receive": {"transport": receive_transport},
            "input": {"device": "test-silence"}, "output": {"device": "test-output"},
            "settings": settings, "muted": true, "deafened": false, "video": true}}));
        let opened = sidecar.next("voice_opened", 5_000).expect("voice_opened");
        sidecar.send(json!({"recv_key": {"sender": PEER.to_string(), "format": 1, "epoch": 0, "key": STANDARD.encode(PEER_KEY)}}));
        accept(&mut receive_rtc, &opened["receive"]["dtls_parameters"]);
        accept(&mut send_rtc, &opened["send"]["dtls_parameters"]);
        send_rtc.direct_api().declare_media("0".into(), MediaKind::Audio);
        {
            let mut api = receive_rtc.direct_api();
            api.declare_media(VIDEO.0.into(), MediaKind::Video);
            api.declare_stream_tx(Ssrc::from(VIDEO.1), Some(Ssrc::from(VIDEO.2)), VIDEO.0.into(), None);
            api.declare_media(SOUND.0.into(), MediaKind::Audio);
            api.declare_stream_tx(Ssrc::from(SOUND.1), None, SOUND.0.into(), None);
        }
        // The peer: a tone sent in the clear to a stand-in of its own, sealed by the node as the
        // stream's sound.
        let (mut peer_rtc, peer_socket, peer_transport) = stand_in();
        let caps = node_json("router_rtp_capabilities.json");
        let (mut mic, mic_opened, _mic_events) = MicSession::open(MicParams { router_rtp_capabilities: caps, transport: peer_transport, e2ee: None, opus: MicOpus::SPEECH }).unwrap();
        accept(&mut peer_rtc, &mic_opened.dtls_parameters);
        peer_rtc.direct_api().declare_media("0".into(), MediaKind::Audio);
        let mut sealer = Encryptor::new(9, 1);
        sealer.set_key(Format::from_id(1).unwrap(), 0, &PEER_KEY);
        let sealer = Arc::new(Mutex::new(sealer));
        let node = Node::start(Side { rtc: receive_rtc, socket: receive_socket, told: false }, Side { rtc: send_rtc, socket: send_socket, told: false }, Some(Side { rtc: peer_rtc, socket: peer_socket, told: false }), sealer.clone());
        mic.start(Box::new(ToneAudioSource::new(Instant::now()).steady(440.0))).unwrap();
        let connected = sidecar.next_where(5_000, |v| v["connected"]["transport"] == "receive").is_some();
        report("receive transport connected", connected, json!({}), &mut failed);
        let data = std::fs::read(testdata(&format!("video/{CLIP}"))).unwrap();
        let units: Vec<Vec<u8>> = h264::access_units(&data).into_iter().map(<[u8]>::to_vec).collect();
        // The pictures 150 ms behind their capture: later than the sound, which is then held.
        let mut sender = Clip { units, sealer, seq: 1, epoch: Instant::now(), lag: Duration::from_millis(150) };

        // 1. A clip decoded as hello advertised for H264: every picture handed out once, in order.
        sidecar.send(add_video(57));
        std::thread::sleep(Duration::from_millis(300));
        sender.send(&node, 0, 60, 30);
        let opened = sidecar.next_where(3_000, |v| v["video_sink_opened"]["sink"] == 57).map(|v| v["video_sink_opened"].clone());
        std::thread::sleep(Duration::from_millis(1_500));
        let got = window.of(57);
        let stats = sidecar.stats(2_000).and_then(|s| video_row(&s, 57));
        let hardware = h264.as_ref().is_some_and(|c| c["hardware"] == true);
        let first = got.first().cloned();
        report(
            "a clip decoded as hello advertised for H264, every picture handed out once and in order",
            got.len() == 60 && in_order(&got) && opened.as_ref().is_some_and(|o| o["hardware"] == hardware) && got.iter().all(|p| p.fds == p.planes && p.planes == 2 && p.modifier == "0x0000000000000000"),
            json!({"pictures": got.len(), "in_order": in_order(&got), "opened": opened, "first": first.map(|p| json!({"width": p.width, "visible_height": p.visible_height, "fds": p.fds, "modifier": p.modifier})), "row": stats}),
            &mut failed,
        );

        // 2. The hardware decoder made to fail: software takes the sink over from a key picture.
        sidecar.send(json!({"test_fail_video": {"sink": 57, "part": "hardware"}}));
        let before = window.of(57).len();
        sender.send(&node, 0, 60, 30);
        let software = sidecar.next_where(3_000, |v| v["video_sink_opened"]["sink"] == 57 && v["video_sink_opened"]["hardware"] == false).map(|v| v["video_sink_opened"].clone());
        std::thread::sleep(Duration::from_millis(1_500));
        let got = window.of(57);
        let after: Vec<Picture> = got[before..].to_vec();
        let stats = sidecar.stats(2_000).and_then(|s| video_row(&s, 57));
        report(
            "after test_fail_video hardware, software decodes and every picture it decoded is handed out in order",
            software.is_some() && in_order(&got) && after.len() >= 30,
            json!({"software": software, "pictures_after": after.len(), "in_order_all": in_order(&got), "row": stats}),
            &mut failed,
        );

        // 3. The sink made to fail.
        sidecar.send(json!({"test_fail_video": {"sink": 57, "part": "sink"}}));
        let asked = Instant::now();
        let failure = sidecar.next_where(2_000, |v| v["video_sink_failed"]["sink"] == 57).map(|v| v["video_sink_failed"].clone());
        let within = asked.elapsed();
        let before = window.of(57).len();
        sender.send(&node, 0, 30, 30);
        std::thread::sleep(Duration::from_millis(500));
        let row = sidecar.stats(2_000).and_then(|s| video_row(&s, 57));
        report(
            "test_fail_video sink: video_sink_failed within 1 s, no picture after, its row failed",
            failure.is_some() && within < Duration::from_secs(1) && window.of(57).len() == before && row.as_ref().is_some_and(|r| r["failed"] == "internal"),
            json!({"failed": failure, "ms": within.as_millis() as u64, "pictures_after": window.of(57).len() - before, "row": row}),
            &mut failed,
        );
        sidecar.send(json!({"remove_sink": {"sink": 57}}));

        // 4. A stream's picture and its sound as one pair (checking the presenter's own reported
        // sync_offset_ms, not heard against shown).
        sidecar.send(add_video(60));
        sidecar.send(json!({"add_sink": {"sink": 61, "client": PEER.to_string(), "kind": "stream_audio", "stream_key": STREAM_KEY, "rtp_parameters": node_json("consumer_stream_audio_opus.json")}}));
        node.todo.send(Do::Sound(true)).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let pairing = std::thread::scope(|scope| {
            let sending = scope.spawn(|| sender.send(&node, 0, 300, 30));
            let mut rows = Vec::new();
            for _ in 0..9 {
                if let Some(stats) = sidecar.stats(2_000) {
                    rows.push(json!({"t_ms": stats["t_ms"], "video": video_row(&stats, 60).map(|r| json!({"sync_offset_ms": r["sync_offset_ms"], "presented": r["frames_presented"], "late": r["frames_dropped"]["late"], "buffer_delay_ms": r["buffer_delay_ms"], "surfaces_held": r["surfaces_held"]})),
                        "sound": audio_row(&stats, 61).map(|r| json!({"sync_hold_ms": r["sync_hold_ms"], "delay_ms": r["delay_ms"], "target_delay_ms": r["target_delay_ms"], "packets": r["packets"], "decrypt_drops": r["decrypt_drops"]}))}));
                }
            }
            sending.join().unwrap();
            rows
        });
        let held = pairing.iter().filter(|r| r["sound"]["sync_hold_ms"].is_number()).count();
        let offsets: Vec<f64> = pairing.iter().skip(3).filter_map(|r| r["video"]["sync_offset_ms"].as_f64()).collect();
        report(
            "a stream's sound and its picture as one pair: the sound held, the presenter's own sync_offset_ms within 30 ms",
            held > 0 && pairing.iter().any(|r| r["sound"]["sync_hold_ms"].as_f64().is_some_and(|h| h > 50.0)) && !offsets.is_empty() && offsets.iter().all(|o| o.abs() <= 30.0),
            json!({"rows": pairing, "pictures": window.of(60).len()}),
            &mut failed,
        );

        // 5. A sink removed while its pictures flow: none handed out more than 50 ms after the request was written.
        let removing = std::thread::scope(|scope| {
            let sending = scope.spawn(|| sender.send(&node, 0, 90, 30));
            std::thread::sleep(Duration::from_millis(1_500));
            let written = Instant::now();
            sidecar.send(json!({"remove_sink": {"sink": 60}}));
            sending.join().unwrap();
            let got = window.of(60);
            let last = got.last().map(|p| p.at.saturating_duration_since(written).as_millis() as i64).unwrap_or(-1);
            (got.len(), last, got.iter().filter(|p| p.at > written + Duration::from_millis(50)).count())
        });
        report(
            "remove_sink while pictures flow: none handed out more than 50 ms after the request was written",
            removing.2 == 0,
            json!({"pictures": removing.0, "last_after_request_ms": removing.1, "later_than_50_ms": removing.2}),
            &mut failed,
        );
        sidecar.send(json!({"remove_sink": {"sink": 61}}));
        node.todo.send(Do::Sound(false)).unwrap();

        // 6. 50 sinks added and removed, each after some pictures: nothing grows.
        std::thread::sleep(Duration::from_millis(500));
        let (fds_before, rss_before) = (fds_of(pid), rss_kb(pid));
        let mut handed = 0;
        for n in 0..50u64 {
            let sink = 100 + n;
            sidecar.send(add_video(sink));
            std::thread::sleep(Duration::from_millis(100));
            sender.send(&node, 0, 8, 60);
            std::thread::sleep(Duration::from_millis(150));
            handed += window.of(sink).len();
            sidecar.send(json!({"remove_sink": {"sink": sink}}));
        }
        std::thread::sleep(Duration::from_millis(1_500));
        let (fds_after, rss_after) = (fds_of(pid), rss_kb(pid));
        let rows = sidecar.stats(2_000).map(|s| s["receive"]["video_sinks"].clone());
        let errors: Vec<Value> = sidecar.errors();
        report(
            "50 video sinks added and removed: no row left, descriptors back",
            rows.as_ref().is_some_and(|r| r == &json!([])) && fds_after <= fds_before + 2,
            json!({"pictures": handed, "rows": rows, "fds": [fds_before, fds_after], "rss_kb": [rss_before, rss_after], "errors": errors}),
            &mut failed,
        );

        // 7. A sink failed before its first stats tick keeps its received, decoded and handed-out
        // counts in its frozen failed row.
        let _ = sidecar.stats(2_000);
        let seen_before_fail = sidecar.seen.len();
        sidecar.send(add_video(200));
        std::thread::sleep(Duration::from_millis(50));
        sender.send(&node, 0, 15, 60);
        let wait_until = Instant::now() + Duration::from_millis(300);
        while window.of(200).len() < 5 && Instant::now() < wait_until {
            std::thread::sleep(Duration::from_millis(5));
        }
        sidecar.send(json!({"test_fail_video": {"sink": 200, "part": "sink"}}));
        let early_failure = sidecar.next_where(1_000, |v| v["video_sink_failed"]["sink"] == 200).map(|v| v["video_sink_failed"].clone());
        let stats_before_fail = sidecar.seen[seen_before_fail..].iter().filter(|v| v.get("stats").is_some()).count();
        std::thread::sleep(Duration::from_millis(50));
        let seen_pictures = window.of(200).len() as u64;
        let early_row = sidecar.stats(2_000).and_then(|s| video_row(&s, 200));
        sidecar.send(json!({"remove_sink": {"sink": 200}}));
        let received_count = early_row.as_ref().and_then(|r| r["frames_received"].as_u64()).unwrap_or(0);
        let bytes_count = early_row.as_ref().and_then(|r| r["bytes"].as_u64()).unwrap_or(0);
        let decoded_count = early_row.as_ref().and_then(|r| r["frames_decoded"].as_u64()).unwrap_or(0);
        let presented_count = early_row.as_ref().and_then(|r| r["frames_presented"].as_u64()).unwrap_or(0);
        report(
            "a sink failed before its first stats tick keeps its received, decoded and handed-out counts in its frozen row",
            early_failure.is_some()
                && stats_before_fail == 0
                && seen_pictures > 0
                && early_row.as_ref().is_some_and(|r| r["failed"] == "internal")
                && received_count >= seen_pictures
                && bytes_count > 0
                && decoded_count >= seen_pictures
                && presented_count >= seen_pictures,
            json!({
                "failed": early_failure,
                "stats_before_fail": stats_before_fail,
                "pictures": seen_pictures,
                "row": early_row,
            }),
            &mut failed,
        );

        // 8. The synthetic source through the presenter.
        sidecar.send(json!({"test_video_source": {"sink": 901, "width": 640, "height": 360, "fps": 30}}));
        std::thread::sleep(Duration::from_millis(3_000));
        sidecar.send(json!({"test_video_source_stats": {}}));
        let source = sidecar.next("test_video_source_stats", 3_000);
        sidecar.send(json!({"test_video_source_stop": {"sink": 901}}));
        let got = window.of(901);
        let numbered: Vec<u64> = got.iter().filter_map(|p| p.test.as_ref().and_then(|t| t["pattern_frame"].as_u64())).collect();
        report(
            "the synthetic source's pictures go through the presenter to the channel, numbered and in order",
            got.len() >= 80 && in_order(&got) && numbered.windows(2).all(|w| w[1] > w[0]),
            json!({"pictures": got.len(), "first_test": got.first().and_then(|p| p.test.clone()), "stats": source}),
            &mut failed,
        );

        mic.close();
        let node_plis = node.plis.load(Ordering::Relaxed);
        drop(node);
        let errors = sidecar.errors();
        println!("{}", json!({"released": window.released.load(Ordering::Relaxed), "errors": errors, "plis_seen_by_node": node_plis}));
        drop(sidecar);
        if !failed.is_empty() {
            eprintln!("did not hold: {failed:?}");
            std::process::exit(1);
        }
    }
}
