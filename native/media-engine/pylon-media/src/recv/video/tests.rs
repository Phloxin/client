// A video sink's worker on its own, without a session or a network: packets handed to it as the
// session's thread hands them, a depacketizer that makes one layer frame of each packet (so
// pictures of several spatial layers can be made as a VP9 webcam sends them), and the commands
// it sends the session read back.

use std::sync::mpsc::{self, Receiver, SyncSender};

use pylon_e2ee::{Codec, Encryptor, Format};

use super::*;
use super::{av1::Av1Depacketizer, depacketize::LONGEST_FRAME, h26x::{H264, H26xDepacketizer}, vp9::{Vp9Depacketizer, testing::{Layout, packetize}}};
use crate::KEY_LEN;

const SENDER: u64 = 77;

/// One layer frame per packet: the payload's first byte is the spatial layer, the second its
/// flags (1 the end of its picture, 2 a key picture, 4 malformed, 8 a stream not received here),
/// the rest the sealed frame.
struct OneFramePerPacket;

const END: u8 = 1;
const KEY: u8 = 2;
const MALFORMED: u8 = 4;
const NOT_RECEIVED: u8 = 8;

impl Depacketizer for OneFramePerPacket {
    fn push(&mut self, packet: &RtpIn<'_>, out: &mut Vec<LayerFrame>) -> Result<(), DepacketizeError> {
        let (spatial, flags) = (packet.payload[0], packet.payload[1]);
        if flags & MALFORMED != 0 {
            return Err(DepacketizeError::Malformed("made malformed"));
        }
        if flags & NOT_RECEIVED != 0 {
            return Err(DepacketizeError::NotReceived("made not received"));
        }
        out.push(LayerFrame {
            rtp_time: packet.rtp_time,
            first_seq: packet.seq,
            last_seq: packet.seq,
            spatial,
            temporal: None,
            key: flags & KEY != 0,
            end_of_picture: flags & END != 0,
            first_arrival: packet.arrival,
            last_arrival: packet.arrival,
            data: packet.payload[2..].to_vec(),
        });
        Ok(())
    }

    fn gap(&mut self) {}

    fn unfinished(&self) -> bool {
        false
    }
}

fn v1() -> Format {
    Format::from_id(1).unwrap()
}

/// A worker of a webcam sink in VP9 whose sender's key is `[1; KEY_LEN]`.
struct Rig {
    packets: Option<SyncSender<VideoPacket>>,
    frames: Receiver<ReceivedFrame>,
    commands: Receiver<Command>,
    counters: Arc<VideoCounters>,
    gate: Gate,
    keys: Arc<Keys>,
    sealer: Encryptor,
    seq: u64,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// Panics on its first packet, as a bug in a depacketizer would.
struct Panics;

impl Depacketizer for Panics {
    fn push(&mut self, _packet: &RtpIn<'_>, _out: &mut Vec<LayerFrame>) -> Result<(), DepacketizeError> {
        panic!("a bug in the depacketizer")
    }

    fn gap(&mut self) {}

    fn unfinished(&self) -> bool {
        false
    }
}

impl Rig {
    /// A short round trip, so a gap is given up within the shortest repair window.
    fn new(queue: usize) -> Rig {
        Rig::with(queue, Duration::from_micros(1), Box::new(OneFramePerPacket))
    }

    fn with(queue: usize, rtt: Duration, depacketizer: Box<dyn Depacketizer>) -> Rig {
        let rig = Rig::keyless(queue, rtt, depacketizer);
        rig.keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
        rig
    }

    /// The sender's key not set yet.
    fn keyless(queue: usize, rtt: Duration, depacketizer: Box<dyn Depacketizer>) -> Rig {
        let keys = Arc::new(Keys::default());
        let (packets, packet_rx) = mpsc::sync_channel(64);
        let (frames, frame_rx) = mpsc::sync_channel(queue);
        let (commands, command_rx) = mpsc::channel();
        let counters = Arc::new(VideoCounters::default());
        counters.rtt_micros.store(rtt.as_micros() as u64, Ordering::Relaxed);
        let gate: Gate = Arc::new(Mutex::new(true));
        let worker = spawn(
            WorkerParams {
                sink: SinkId(5),
                codec: RecvCodec::Vp9,
                depacketizer,
                opener: Some(Opener { keys: keys.clone(), sender: SENDER, source: Source::webcam() }),
                frames,
                gate: gate.clone(),
                session: SessionLink { commands, wake: None },
                counters: counters.clone(),
                reports: SenderReports::default(),
                tap: None,
            },
            packet_rx,
        )
        .unwrap();
        let mut sealer = Encryptor::new(0, 0);
        sealer.set_key(v1(), 0, &[1; KEY_LEN]);
        Rig { packets: Some(packets), frames: frame_rx, commands: command_rx, counters, gate, keys, sealer, seq: 1000, worker: Some(worker) }
    }

    /// Sends one layer frame of the picture at `rtp_time` as the next packet, sealed by the
    /// sender, or by `sealer` when given.
    fn layer(&mut self, rtp_time: u32, spatial: u8, flags: u8, plain: &[u8], sealer: Option<&mut Encryptor>) {
        let sealer = sealer.unwrap_or(&mut self.sealer);
        let sealed = sealer.encrypt(Codec::Vp9, &Source::webcam(), plain).unwrap();
        let payload = [&[spatial, flags][..], &sealed].concat();
        self.send(self.seq, rtp_time, payload);
        self.seq += 1;
    }

    fn send(&self, seq: u64, rtp_time: u32, payload: Vec<u8>) {
        self.send_marked(seq, rtp_time, false, payload);
    }

    fn send_marked(&self, seq: u64, rtp_time: u32, marker: bool, payload: Vec<u8>) {
        let packet = VideoPacket { seq, rtp_time, marker, payload: Arc::from(payload), arrival: Instant::now() };
        self.packets.as_ref().unwrap().send(packet).unwrap();
    }

    /// Sends the picture at `rtp_time` as the node forwards a VP9 webcam: each of `layers` sealed on
    /// its own and packetized with VP9 payload descriptors, the marker on the last packet of the
    /// last layer. A key picture is the sender's whole one (its upper layers predicted from the
    /// layer below); otherwise each layer is predicted from the picture before. The packets named
    /// in `lost` (layer, index in its layer frame) are not sent, their sequence numbers taken.
    fn vp9_picture(&mut self, rtp_time: u32, key: bool, layers: &[u8], lost: &[(u8, usize)]) {
        for (n, &spatial) in layers.iter().enumerate() {
            let layout = Layout::chromium(1, spatial, 0, key, key && spatial == 0);
            let sealed = self.sealer.encrypt(Codec::Vp9, &Source::webcam(), &big_plain(rtp_time, spatial)).unwrap();
            let payloads = packetize(&sealed, &layout, 1100);
            let count = payloads.len();
            for (i, payload) in payloads.into_iter().enumerate() {
                let seq = self.seq;
                self.seq += 1;
                if !lost.contains(&(spatial, i)) {
                    self.send_marked(seq, rtp_time, n + 1 == layers.len() && i + 1 == count, payload);
                }
            }
        }
    }

    /// The pictures handed out until none came for 300 ms.
    fn pictures(&self) -> Vec<ReceivedFrame> {
        let mut got = Vec::new();
        while let Ok(frame) = self.frames.recv_timeout(Duration::from_millis(300)) {
            got.push(frame);
        }
        got
    }

    /// The key frame requests and failures sent since the last look.
    fn asked(&self) -> (usize, Vec<(VideoSinkFailure, String)>) {
        let (mut keys, mut failed) = (0, Vec::new());
        for command in self.commands.try_iter() {
            match command {
                Command::KeyFrame(SinkId(5)) => keys += 1,
                Command::VideoFailed(SinkId(5), reason, message) => failed.push((reason, message)),
                _ => panic!("a command a worker does not send"),
            }
        }
        (keys, failed)
    }

    /// When each key frame request of the next `within` came, from now.
    fn requests(&self, within: Duration) -> Vec<Duration> {
        let from = Instant::now();
        let mut at = Vec::new();
        while let Some(left) = within.checked_sub(from.elapsed()) {
            match self.commands.recv_timeout(left) {
                Ok(Command::KeyFrame(SinkId(5))) => at.push(from.elapsed()),
                Ok(_) => panic!("a command other than a key frame request"),
                Err(_) => break,
            }
        }
        at
    }

    /// Waits for the next key frame request, at most 10 s.
    fn a_request(&self) {
        assert!(matches!(self.commands.recv_timeout(Duration::from_secs(10)), Ok(Command::KeyFrame(SinkId(5)))), "no key frame asked for");
    }

    fn count(&self, counter: &AtomicU64) -> u64 {
        counter.load(Ordering::Relaxed)
    }

    /// Waits until `done` says so, at most 10 s. What a test waits for is the worker working through
    /// a burst of pictures, which a slow machine takes far longer over than any wait chosen to suit a
    /// fast one; a state that never comes is left to fail at the assertion after the wait.
    fn wait_for(&self, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// A worker of a sink in a session without E2EE, on no thread: packets given to it and the instants
/// it looks at are the test's, in milliseconds from its start.
struct Driven {
    worker: Worker,
    frames: Receiver<ReceivedFrame>,
    commands: Receiver<Command>,
    start: Instant,
}

impl Driven {
    fn new(queue: usize, rtt: Duration, depacketizer: Box<dyn Depacketizer>) -> Driven {
        let (frames, frame_rx) = mpsc::sync_channel(queue);
        let (commands, command_rx) = mpsc::channel();
        let counters = Arc::new(VideoCounters::default());
        counters.rtt_micros.store(rtt.as_micros() as u64, Ordering::Relaxed);
        let worker = Worker::new(WorkerParams {
            sink: SinkId(5),
            codec: RecvCodec::Vp9,
            depacketizer,
            opener: None,
            frames,
            gate: Arc::new(Mutex::new(true)),
            session: SessionLink { commands, wake: None },
            counters,
            reports: SenderReports::default(),
            tap: None,
        });
        Driven { worker, frames: frame_rx, commands: command_rx, start: Instant::now() }
    }

    fn at(&self, ms: u64) -> Instant {
        self.start + Duration::from_millis(ms)
    }

    /// A packet that came at `ms`, into the worker's buffer.
    fn packet(&mut self, ms: u64, seq: u64, rtp_time: u32, marker: bool, payload: &[u8]) {
        let arrival = self.at(ms);
        self.worker.arrived(VideoPacket { seq, rtp_time, marker, payload: Arc::from(payload), arrival });
    }

    /// The worker looks at what it has at `ms`.
    fn look(&mut self, ms: u64) {
        self.look_at(self.at(ms));
    }

    fn look_at(&mut self, now: Instant) {
        self.worker.drain(now).unwrap();
        self.worker.ask_again(now);
    }

    /// The worker looks whenever its own timers say, up to `ms`. When it asked for a key frame, in
    /// milliseconds.
    fn wait_until(&mut self, ms: u64) -> Vec<u64> {
        let mut asked = Vec::new();
        while let Some(next) = self.worker.buffer.deadline().into_iter().chain(self.worker.ask_again_at()).min() {
            if next > self.at(ms) {
                break;
            }
            self.look_at(next);
            asked.extend(std::iter::repeat_n((next - self.start).as_millis() as u64, self.asked()));
        }
        asked
    }

    /// Every picture out, the queue emptied as a consumer does.
    fn pictures(&mut self) -> Vec<ReceivedFrame> {
        let mut got = Vec::new();
        while let Ok(frame) = self.frames.try_recv() {
            got.push(frame);
            self.worker.feed();
        }
        got
    }

    /// The key frame requests since the last look.
    fn asked(&self) -> usize {
        self.commands.try_iter().filter(|command| matches!(command, Command::KeyFrame(SinkId(5)))).count()
    }

    fn count(&self, counter: &AtomicU64) -> u64 {
        counter.load(Ordering::Relaxed)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // The session dropping the packet sender ends the worker.
        self.packets = None;
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

fn plain(picture: u8, spatial: u8) -> Vec<u8> {
    vec![picture, spatial, 0xab, 0xcd, picture ^ spatial]
}

/// A layer frame of three packets or more, as `Rig::vp9_picture` sends it.
fn big_plain(rtp_time: u32, spatial: u8) -> Vec<u8> {
    (0..2900u32).map(|i| (i.wrapping_mul(31) ^ rtp_time ^ u32::from(spatial)) as u8).collect()
}

#[test]
fn each_layer_frame_opens_on_its_own_and_a_pictures_layers_are_joined_in_one_frame() {
    let mut rig = Rig::new(8);
    for spatial in 0..3 {
        // As Chromium seals a key picture of three layers: only the base layer is a key frame, the
        // upper ones depend on the layer below.
        let flags = if spatial == 0 { KEY } else { 0 } | if spatial == 2 { END } else { 0 };
        rig.layer(0, spatial, flags, &plain(0, spatial), None);
    }
    for spatial in 0..2 {
        rig.layer(3000, spatial, if spatial == 1 { END } else { 0 }, &plain(1, spatial), None);
    }
    let got = rig.pictures();
    assert_eq!(got.len(), 2, "{got:?}");
    for (n, (frame, layers)) in got.iter().zip([3u8, 2]).enumerate() {
        let n = n as u8;
        assert_eq!((frame.sink, frame.codec, frame.key, frame.rtp_time), (SinkId(5), RecvCodec::Vp9, n == 0, 3000 * u32::from(n)));
        let expected: Vec<u8> = (0..layers).flat_map(|s| plain(n, s)).collect();
        assert_eq!(frame.data, expected);
        let spans: Vec<LayerSpan> = (0..layers).map(|s| LayerSpan { spatial: s, range: 5 * s as usize..5 * (s as usize + 1) }).collect();
        assert_eq!(frame.layers, spans);
        assert!(frame.complete >= frame.arrival);
        // No sender report yet.
        assert_eq!(frame.capture_time, None);
    }
    // What is logged of a frame has its size, not its bytes.
    assert!(format!("{:?}", got[0]).contains("bytes: 15"));
    assert_eq!((rig.count(&rig.counters.frames_received), rig.count(&rig.counters.key_frames)), (2, 1));
    assert_eq!(rig.asked(), (0, vec![]));
}

#[test]
fn a_layer_frame_that_does_not_open_drops_its_picture_and_the_next_that_opens_asks_for_a_key_frame() {
    let mut rig = Rig::new(8);
    let mut stranger = Encryptor::new(0, 500);
    stranger.set_key(v1(), 0, &[2; KEY_LEN]);
    rig.layer(0, 0, KEY, &plain(0, 0), None);
    rig.layer(0, 1, END, &plain(0, 1), None);
    // Picture 1's upper layer sealed with another key: the picture goes whole.
    rig.layer(3000, 0, 0, &plain(1, 0), None);
    rig.layer(3000, 1, END, &plain(1, 1), Some(&mut stranger));
    assert_eq!(rig.frames.recv_timeout(Duration::from_secs(2)).map(|f| f.rtp_time), Ok(0));
    rig.wait_for(|| rig.counters.decrypt_drops().auth == 1);
    assert!(matches!(rig.frames.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert_eq!(rig.asked(), (0, vec![]), "no immediate key frame request on a single auth drop");
    // Picture 2 opens: dropped (it needs picture 1), and a key frame is asked for.
    rig.layer(6000, 0, 0, &plain(2, 0), None);
    rig.layer(6000, 1, END, &plain(2, 1), None);
    rig.a_request();
    assert!(rig.pictures().is_empty());
    // The key picture comes.
    rig.layer(9000, 0, KEY, &plain(3, 0), None);
    rig.layer(9000, 1, END, &plain(3, 1), None);
    rig.layer(12000, 0, END, &plain(4, 0), None);
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| (f.rtp_time, f.key)).collect::<Vec<_>>(), vec![(9000, true), (12000, false)]);
    assert_eq!(rig.counters.decrypt_drops(), DecryptDrops { auth: 1, ..Default::default() });
    let c = &rig.counters;
    assert_eq!((rig.count(&c.frames_received), rig.count(&c.frames_dropped_incomplete), rig.count(&c.key_frames)), (3, 1, 2));
}

#[test]
fn a_picture_whose_end_never_comes_goes_on_with_the_layers_that_came() {
    let mut rig = Rig::new(8);
    // The node forwards the lowest layer alone, and the end of the picture is not marked on it.
    rig.layer(0, 0, KEY, &plain(0, 0), None);
    rig.layer(3000, 0, 0, &plain(1, 0), None);
    rig.layer(6000, 0, END, &plain(2, 0), None);
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| (f.rtp_time, f.layers.len())).collect::<Vec<_>>(), vec![(0, 1), (3000, 1), (6000, 1)]);
}

#[test]
fn before_the_first_key_picture_nothing_goes_out_and_one_is_asked_for() {
    let mut rig = Rig::new(8);
    rig.layer(0, 0, END, &plain(0, 0), None);
    rig.layer(3000, 0, END, &plain(1, 0), None);
    rig.a_request();
    assert!(rig.pictures().is_empty());
    rig.layer(6000, 0, KEY | END, &plain(2, 0), None);
    assert_eq!(rig.pictures().len(), 1);
    assert_eq!(rig.count(&rig.counters.frames_dropped_incomplete), 2);
}

#[test]
fn a_gap_given_up_asks_for_a_key_frame_and_only_a_key_picture_follows() {
    let mut rig = Rig::new(8);
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    // One sequence number skipped: never repaired.
    rig.seq += 1;
    rig.layer(3000, 0, END, &plain(1, 0), None);
    rig.layer(6000, 0, END, &plain(2, 0), None);
    rig.a_request();
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0]);
    assert_eq!(rig.count(&rig.counters.packets_lost), 1);
    rig.layer(9000, 0, KEY | END, &plain(3, 0), None);
    assert_eq!(rig.pictures().iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![9000]);
    // The gap's picture, and the two that came while waiting.
    assert_eq!(rig.count(&rig.counters.frames_dropped_incomplete), 3);
}

#[test]
fn a_gap_whose_repair_would_take_longer_than_400_ms_is_given_up_at_400_ms_asks_for_a_key_frame_and_the_key_picture_goes_on() {
    // A 150 ms round trip: a repair would be waited for 660 ms, past the 400 ms ceiling.
    let mut rig = Rig::with(8, Duration::from_millis(150), Box::new(OneFramePerPacket));
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    // One sequence number skipped: never repaired.
    rig.seq += 1;
    let sent = Instant::now();
    rig.layer(6000, 0, END, &plain(2, 0), None);
    let mut asked_at = None;
    rig.wait_for(|| {
        if rig.asked().0 > 0 {
            asked_at = Some(Instant::now());
        }
        asked_at.is_some()
    });
    let waited = asked_at.map(|at| at - sent);
    rig.layer(9000, 0, KEY | END, &plain(3, 0), None);
    rig.layer(12000, 0, END, &plain(4, 0), None);
    let got = rig.pictures();
    println!("key frame asked {waited:?} after the packet behind the gap; pictures {:?}", got.iter().map(|f| f.rtp_time).collect::<Vec<_>>());
    assert!(waited.is_some_and(|w| w >= Duration::from_millis(395) && w <= Duration::from_millis(700)), "{waited:?}");
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 9000, 12000]);
    assert_eq!(rig.count(&rig.counters.packets_lost), 1);
}

#[test]
fn a_reordered_packet_takes_its_place_before_anything_after_it_goes_on() {
    let mut rig = Rig::new(8);
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    let sealed = |rig: &mut Rig, n: u8| [&[0, END][..], &rig.sealer.encrypt(Codec::Vp9, &Source::webcam(), &plain(n, 0)).unwrap()].concat();
    let (one, two) = (sealed(&mut rig, 1), sealed(&mut rig, 2));
    rig.send(1002, 6000, two);
    rig.send(1001, 3000, one);
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 3000, 6000]);
    assert_eq!(rig.count(&rig.counters.packets_lost), 0);
}

#[test]
fn the_backlog_holds_what_a_repair_window_can_release_at_up_to_60_pictures_a_second() {
    assert_eq!(backlog_limits(Duration::from_millis(80)), (6, BACKLOG_LEAST_BYTES));
    assert_eq!(backlog_limits(Duration::from_millis(290)), (19, 2_320_000));
    assert_eq!(backlog_limits(Duration::from_millis(600)), (37, 4_800_000));
}

/// The pictures the backlog of a `Rig::new` worker takes.
fn backlog_of_rig() -> usize {
    backlog_limits(repair_wait(Some(Duration::from_micros(1))).longest).0
}

#[test]
fn a_gap_repaired_130_ms_late_at_60_pictures_a_second_with_a_100_ms_round_trip_is_delivered_whole_and_asks_for_no_key_frame() {
    let mut driven = Driven::new(VIDEO_FRAME_QUEUE, Duration::from_millis(100), Box::new(OneFramePerPacket));
    let tick = 1500;
    let picture = |n: u64| [&[0, if n == 0 { KEY | END } else { END }][..], &plain(n as u8, 0)].concat();
    let shown = |n: u64| n * 1000 / 60;
    driven.packet(shown(0), 1000, 0, false, &picture(0));
    driven.look(shown(0));
    // Picture 1's packet lost on its way. Its repair comes a round trip and a NACK tick after the
    // loss shows, 130 ms: 8 pictures later at 60 a second, all of them held behind it.
    let repaired = shown(2) + 130;
    for n in 2..10u64 {
        driven.packet(shown(n), 1000 + n, tick * n as u32, false, &picture(n));
        driven.look(shown(n));
    }
    assert!(shown(9) < repaired && repaired < shown(10));
    driven.look(repaired - 1);
    assert_eq!(driven.count(&driven.worker.counters.frames_received), 1, "the rest is held behind the gap");
    driven.packet(repaired, 1001, tick, false, &picture(1));
    driven.look(repaired);
    for n in 10..12u64 {
        driven.packet(shown(n), 1000 + n, tick * n as u32, false, &picture(n));
        driven.look(shown(n));
    }
    // The consumer took nothing until all of it was out: the queue's four and eight more.
    let got = driven.pictures();
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), (0..12).map(|n| tick * n).collect::<Vec<_>>());
    assert!(got.iter().enumerate().all(|(n, f)| f.data == plain(n as u8, 0)));
    assert_eq!(driven.asked(), 0);
    let c = &driven.worker.counters;
    assert_eq!(
        (driven.count(&c.packets_lost), driven.count(&c.frames_dropped_incomplete), driven.count(&c.frames_dropped_behind), driven.count(&c.frames_received)),
        (0, 0, 0, 12)
    );
}

#[test]
fn a_full_queue_and_backlog_drop_the_next_picture_ask_for_a_key_frame_and_wait_for_one() {
    let mut rig = Rig::new(2);
    let kept = 2 + backlog_of_rig() as u32;
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    for n in 1..kept + 3 {
        rig.layer(3000 * n, 0, END, &plain(n as u8, 0), None);
    }
    let c = &rig.counters;
    let mut asked = 0;
    rig.wait_for(|| {
        asked += rig.asked().0;
        rig.count(&c.frames_dropped_behind) >= 1 && rig.count(&c.frames_dropped_incomplete) >= 2 && asked >= 1
    });
    // The queue's two and the backlog's kept, the next dropped as behind, the two after it while
    // waiting for a key picture.
    assert_eq!((rig.count(&c.frames_dropped_behind), rig.count(&c.frames_dropped_incomplete)), (1, 2));
    assert_eq!(asked + rig.asked().0, 1);
    assert_eq!(rig.pictures().iter().map(|f| f.rtp_time).collect::<Vec<_>>(), (0..kept).map(|n| 3000 * n).collect::<Vec<_>>());
    rig.layer(3000 * (kept + 3), 0, KEY | END, &plain(0, 0), None);
    assert_eq!(rig.pictures().iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![3000 * (kept + 3)]);
    assert_eq!(rig.count(&rig.counters.frames_received), u64::from(kept) + 1);
}

#[test]
fn a_key_picture_that_finds_the_backlog_full_takes_its_place_and_asks_for_nothing() {
    let mut rig = Rig::new(2);
    let kept = 2 + backlog_of_rig() as u32;
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    for n in 1..kept {
        rig.layer(3000 * n, 0, END, &plain(n as u8, 0), None);
    }
    rig.layer(3000 * kept, 0, KEY | END, &plain(0, 0), None);
    rig.layer(3000 * (kept + 1), 0, END, &plain(1, 0), None);
    rig.wait_for(|| rig.count(&rig.counters.frames_dropped_behind) >= backlog_of_rig() as u64);
    // What the queue holds goes on; the backlog's pictures are not needed before a key picture.
    assert_eq!(rig.pictures().iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 3000, 3000 * kept, 3000 * (kept + 1)]);
    assert_eq!(rig.count(&rig.counters.frames_dropped_behind), backlog_of_rig() as u64);
    assert_eq!(rig.asked(), (0, vec![]));
}

#[test]
fn the_backlog_is_bounded_in_bytes_as_well() {
    let mut rig = Rig::new(2);
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    rig.layer(3000, 0, END, &plain(1, 0), None);
    // Two pictures over half the backlog's bytes each: the first is kept, the second is behind.
    let large = vec![7u8; backlog_limits(repair_wait(Some(Duration::from_micros(1))).longest).1 / 2 + 1];
    rig.layer(6000, 0, END, &large, None);
    rig.layer(9000, 0, END, &large, None);
    let mut asked = 0;
    rig.wait_for(|| {
        asked += rig.asked().0;
        rig.count(&rig.counters.frames_dropped_behind) >= 1 && asked >= 1
    });
    assert_eq!(rig.count(&rig.counters.frames_dropped_behind), 1);
    assert_eq!(asked + rig.asked().0, 1);
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 3000, 6000]);
    assert_eq!(got[2].data, large);
}

#[test]
fn pictures_waiting_in_the_backlog_are_not_handed_out_once_the_gate_is_closed() {
    let mut rig = Rig::new(2);
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    for n in 1..4u8 {
        rig.layer(3000 * u32::from(n), 0, END, &plain(n, 0), None);
    }
    // The queue's two are out; the backlog's two cannot be seen filling, so a moment is given for it.
    rig.wait_for(|| rig.count(&rig.counters.frames_received) >= 2);
    std::thread::sleep(Duration::from_millis(100));
    *rig.gate.lock().unwrap() = false;
    // The queue's two were handed out before; the backlog's two never are.
    assert_eq!(rig.pictures().iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 3000]);
    assert_eq!(rig.count(&rig.counters.frames_received), 2);
}

#[test]
fn a_malformed_packet_gives_up_its_picture_and_a_stream_not_received_fails_the_sink() {
    let mut rig = Rig::new(8);
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    rig.layer(3000, 0, MALFORMED, &plain(1, 0), None);
    rig.layer(6000, 0, END, &plain(2, 0), None);
    rig.a_request();
    assert_eq!(rig.pictures().len(), 1);
    rig.asked();
    rig.layer(9000, 0, NOT_RECEIVED, &plain(3, 0), None);
    // The worker ends: its channel ends once drained, and the session is told why.
    assert_eq!(rig.frames.recv_timeout(Duration::from_secs(2)).map(|_| ()), Err(mpsc::RecvTimeoutError::Disconnected));
    assert_eq!(rig.asked(), (0, vec![(VideoSinkFailure::Stream, "made not received".to_string())]));
    assert!(!*rig.gate.lock().unwrap());
}

#[test]
fn a_worker_that_panics_fails_the_sink_as_internal() {
    let mut rig = Rig::with(8, Duration::from_micros(1), Box::new(Panics));
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    let Ok(Command::VideoFailed(SinkId(5), reason, message)) = rig.commands.recv_timeout(Duration::from_secs(2)) else {
        panic!("no failure told");
    };
    assert_eq!((reason, message.as_str()), (VideoSinkFailure::Internal, "the sink's thread ended: a bug in the depacketizer"));
    assert_eq!(rig.frames.recv_timeout(Duration::from_secs(2)).map(|_| ()), Err(mpsc::RecvTimeoutError::Disconnected));
    assert!(!*rig.gate.lock().unwrap());
}

#[test]
fn nothing_is_handed_out_once_the_gate_is_closed() {
    let mut rig = Rig::new(8);
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    assert_eq!(rig.pictures().len(), 1);
    *rig.gate.lock().unwrap() = false;
    rig.layer(3000, 0, END, &plain(1, 0), None);
    assert!(rig.pictures().is_empty());
    // Counted are the pictures handed on.
    assert_eq!(rig.count(&rig.counters.frames_received), 1);
}

#[test]
fn pictures_of_three_sealed_layers_are_joined_whole_by_the_real_vp9_depacketizer() {
    let mut rig = Rig::with(8, Duration::from_micros(1), Box::new(Vp9Depacketizer::default()));
    rig.vp9_picture(0, true, &[0, 1, 2], &[]);
    // The node forwards the top layer alone for a while, then the lowest.
    rig.vp9_picture(3000, false, &[2], &[]);
    rig.vp9_picture(6000, false, &[0], &[]);
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| (f.rtp_time, f.key, f.layers.iter().map(|l| l.spatial).collect::<Vec<_>>())).collect::<Vec<_>>(), vec![(0, true, vec![0, 1, 2]), (3000, false, vec![2]), (6000, false, vec![0])]);
    // Each layer frame opened on its own, to the bytes that were sealed.
    for (frame, layers) in got.iter().zip([vec![0u8, 1, 2], vec![2], vec![0]]) {
        let expected: Vec<u8> = layers.iter().flat_map(|s| big_plain(frame.rtp_time, *s)).collect();
        assert_eq!(frame.data, expected);
        assert!(frame.layers.iter().all(|l| l.range.len() == 2900));
    }
    assert_eq!(rig.asked(), (0, vec![]));
}

#[test]
fn the_upper_layers_that_survive_the_loss_of_a_key_pictures_lower_layer_are_never_taken_for_a_key_picture() {
    // A packet of the key picture's base layer or of its second layer is given up (first,
    // middle, last of each). The layers after it still arrive whole and open, with P clear, but
    // they are predicted from a layer that did not come: the picture is dropped, the delta
    // picture after it too, and the next whole key picture is the first one delivered.
    for lost in [(0u8, 0usize), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)] {
        let mut rig = Rig::with(8, Duration::from_micros(1), Box::new(Vp9Depacketizer::default()));
        rig.vp9_picture(0, true, &[0, 1, 2], &[]);
        rig.vp9_picture(3000, true, &[0, 1, 2], &[lost]);
        rig.vp9_picture(6000, false, &[2], &[]);
        rig.vp9_picture(9000, true, &[0, 1, 2], &[]);
        let got = rig.pictures();
        assert_eq!(got.iter().map(|f| (f.rtp_time, f.key, f.layers.len())).collect::<Vec<_>>(), vec![(0, true, 3), (9000, true, 3)], "lost {lost:?}");
        // Nothing failed to open: the layers that came were whole and sealed right.
        assert_eq!(rig.counters.decrypt_drops(), DecryptDrops::default(), "lost {lost:?}");
        let (keys, failed) = rig.asked();
        assert!(keys >= 1 && failed.is_empty(), "lost {lost:?}");
        assert_eq!((rig.count(&rig.counters.frames_received), rig.count(&rig.counters.key_frames), rig.count(&rig.counters.packets_lost)), (2, 2, 1), "lost {lost:?}");
    }
}

/// That `at` are the requests of a need that lasts, `within` long: the first within 300 ms, then
/// 250 ms, 500 ms and every second after the one before.
fn asked_by_the_backoff(at: &[Duration], within: Duration) {
    println!("key frame requests at {at:?} in {within:?}");
    assert!(at.first().is_some_and(|first| *first <= Duration::from_millis(300)), "{at:?}");
    let waits: Vec<u128> = at.windows(2).map(|pair| (pair[1] - pair[0]).as_millis()).collect();
    let wanted = [250, 500].into_iter().chain(std::iter::repeat(1000));
    assert!(waits.len() >= 4, "{at:?}");
    for (wait, wanted) in waits.iter().zip(wanted) {
        // A request is told apart by when the test read it, which load delays.
        assert!((wanted - 100..=wanted + 200).contains(wait), "{waits:?}");
    }
}

/// The key picture at `rtp_time` whole, handed out, and nothing asked for the 3 s after it.
fn a_key_picture_ends_it(rig: &mut Rig, rtp_time: u32) {
    rig.vp9_picture(rtp_time, true, &[0], &[]);
    loop {
        let frame = rig.frames.recv_timeout(Duration::from_secs(5)).expect("the key picture");
        if frame.rtp_time == rtp_time {
            assert!(frame.key);
            break;
        }
    }
    // What was asked before it was handed out.
    rig.asked();
    assert_eq!(rig.requests(Duration::from_secs(3)), Vec::<Duration>::new(), "asked for after the key picture");
}

fn vp9_rig() -> Rig {
    Rig::with(8, Duration::from_micros(1), Box::new(Vp9Depacketizer::default()))
}

/// Four waits of the backoff and what the first request takes.
const BACKOFF: Duration = Duration::from_millis(3300);

#[test]
fn a_picture_whose_last_packet_is_lost_before_the_screen_goes_still_is_asked_for_again_until_a_key_picture_comes() {
    let mut rig = vp9_rig();
    rig.vp9_picture(0, true, &[0], &[]);
    assert_eq!(rig.frames.recv_timeout(Duration::from_secs(5)).map(|f| f.rtp_time), Ok(0));
    rig.vp9_picture(3000, false, &[0], &[(0, 2)]);
    asked_by_the_backoff(&rig.requests(BACKOFF), BACKOFF);
    a_key_picture_ends_it(&mut rig, 6000);
}

#[test]
fn a_request_after_a_given_up_gap_that_nothing_answers_is_made_again_until_a_key_picture_comes() {
    let mut rig = vp9_rig();
    rig.vp9_picture(0, true, &[0], &[]);
    assert_eq!(rig.frames.recv_timeout(Duration::from_secs(5)).map(|f| f.rtp_time), Ok(0));
    rig.vp9_picture(3000, false, &[0], &[(0, 1)]);
    asked_by_the_backoff(&rig.requests(BACKOFF), BACKOFF);
    assert_eq!(rig.count(&rig.counters.packets_lost), 1);
    a_key_picture_ends_it(&mut rig, 6000);
}

#[test]
fn a_key_picture_whose_last_packet_is_lost_is_asked_for_again_until_a_whole_one_comes() {
    let mut rig = vp9_rig();
    rig.vp9_picture(0, true, &[0], &[]);
    assert_eq!(rig.frames.recv_timeout(Duration::from_secs(5)).map(|f| f.rtp_time), Ok(0));
    // A gap asks for a key picture, and the one that answers it loses its end.
    rig.vp9_picture(3000, false, &[0], &[(0, 1)]);
    assert!(!rig.requests(Duration::from_millis(200)).is_empty());
    rig.vp9_picture(6000, true, &[0], &[(0, 2)]);
    asked_by_the_backoff(&rig.requests(BACKOFF), BACKOFF);
    a_key_picture_ends_it(&mut rig, 9000);
}

#[test]
fn a_key_picture_dropped_for_want_of_its_key_is_asked_for_again_once_the_key_is_set() {
    let mut rig = Rig::keyless(8, Duration::from_micros(1), Box::new(Vp9Depacketizer::default()));
    rig.vp9_picture(0, true, &[0], &[]);
    rig.wait_for(|| rig.counters.decrypt_drops().no_key == 1);
    // Without the key another would not open either.
    assert_eq!(rig.requests(Duration::from_millis(1500)), Vec::<Duration>::new());
    // Another sender's key changes nothing for this one.
    rig.keys.set_key(SENDER + 1, v1(), 0, [2; KEY_LEN]);
    assert_eq!(rig.requests(Duration::from_millis(500)), Vec::<Duration>::new());
    rig.keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
    asked_by_the_backoff(&rig.requests(BACKOFF), BACKOFF);
    a_key_picture_ends_it(&mut rig, 3000);
}

#[test]
fn a_sink_that_needs_nothing_does_not_wake_for_2_s() {
    let mut rig = vp9_rig();
    rig.vp9_picture(0, true, &[0], &[]);
    rig.vp9_picture(3000, false, &[0], &[]);
    assert_eq!(rig.pictures().len(), 2);
    let before = rig.count(&rig.counters.passes);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(rig.count(&rig.counters.passes) - before, 0);
    assert_eq!(rig.asked(), (0, vec![]));
}

#[test]
fn an_h264_access_unit_that_never_ends_is_given_up_a_key_frame_asked_for_and_the_next_key_picture_goes_out() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(H26xDepacketizer::<H264>::default()));
    let fragment = |header: u8| [vec![0x7c, header, 0x88], vec![0x55; 1100]].concat();
    for seq in 0..60_000u64 {
        driven.packet(0, seq, 0, false, &fragment(if seq == 0 { 0x85 } else { 0x05 }));
        driven.look(0);
    }
    assert_eq!((driven.asked(), driven.count(&driven.worker.counters.frames_dropped_incomplete)), (1, 1));
    // SPS 0, PPS 0 and an IDR slice of it, in one aggregation packet.
    let key: [&[u8]; 3] = [&[0x67, 0x42, 0xc0, 0x1e, 0x80, 1], &[0x68, 0xe0, 1], &[0x65, 0x88, 0xc0, 1, 2, 3]];
    let whole: Vec<u8> = std::iter::once(0x78).chain(key.iter().flat_map(|unit| [&(unit.len() as u16).to_be_bytes()[..], unit].concat())).collect();
    driven.packet(1, 60_000, 3000, true, &whole);
    driven.look(1);
    assert_eq!(driven.pictures().iter().map(|f| (f.rtp_time, f.key)).collect::<Vec<_>>(), vec![(3000, true)]);
}

#[test]
fn layer_frames_of_one_picture_without_its_end_are_given_up_past_the_layers_and_the_length_a_picture_has() {
    // Whole layer frame after whole layer frame at one timestamp, never the marker: small ones, more
    // than VP9 has spatial layers; and large ones, few but longer together than any picture.
    let layout = Layout::chromium(1, 0, 0, true, false);
    for (what, len, count) in [("small", 1000, 60_000u64), ("large", LONGEST_FRAME / 4, 20)] {
        let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(Vp9Depacketizer::default()));
        let whole = packetize(&vec![7; len], &layout, len + 100).remove(0);
        let mut most = (0, 0);
        for seq in 0..count {
            driven.packet(0, seq, 0, false, &whole);
            driven.look(0);
            let held = driven.worker.picture.as_ref().map_or((0, 0), |picture| (picture.data.len(), picture.layers.len()));
            most = (most.0.max(held.0), most.1.max(held.1));
        }
        assert!(most.0 <= LONGEST_FRAME && most.1 <= 8, "{what}: {} bytes in {} layer frames held", most.0, most.1);
        assert_eq!((driven.asked(), driven.count(&driven.worker.counters.frames_dropped_incomplete)), (1, 1), "{what}");
        // The rest of that picture is no picture, its marker or not; the next key picture is.
        driven.packet(1, count, 0, true, &whole);
        driven.packet(1, count + 1, 3000, true, &whole);
        driven.look(1);
        assert_eq!(driven.pictures().iter().map(|f| (f.rtp_time, f.key, f.data.len())).collect::<Vec<_>>(), vec![(3000, true, len)], "{what}");
    }
}

#[test]
fn a_picture_is_complete_when_the_last_of_its_packets_to_come_came() {
    // The middle packet of three repaired 40 ms after the last came.
    let layout = Layout::chromium(1, 0, 0, true, false);
    let payloads = packetize(&[7; 2900], &layout, 1100);
    assert_eq!(payloads.len(), 3);
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(Vp9Depacketizer::default()));
    for (seq, ms) in [(0, 0), (2, 10), (1, 50)] {
        driven.packet(ms, seq, 0, seq == 2, &payloads[seq as usize]);
        driven.look(ms);
    }
    let got = driven.pictures();
    assert_eq!(got.iter().map(|f| (f.arrival, f.complete)).collect::<Vec<_>>(), vec![(driven.at(0), driven.at(50))]);
}

/// A codec, its depacketizer, and the packets that begin a frame, go on with it and end it.
type ThreePackets = (&'static str, Box<dyn Depacketizer>, [Vec<u8>; 3]);

fn frames_of_three_packets() -> Vec<ThreePackets> {
    let vp9 = packetize(&[7; 2900], &Layout::chromium(1, 0, 0, true, false), 1100);
    // A key slice in three fragments (its sets not sent, so it is not taken for a key picture).
    let h264 = [vec![0x7c, 0x85, 0x88, 0x80, 1], vec![0x7c, 0x05, 2], vec![0x7c, 0x45, 3]];
    // An OBU of a new sequence in three fragments: Z and Y, one element, N on the first.
    let av1 = [vec![0x58, 0x30, 1], vec![0xd0, 2], vec![0x90, 3]];
    vec![
        ("VP9", Box::new(Vp9Depacketizer::default()), vp9.try_into().unwrap()),
        ("H264", Box::new(H26xDepacketizer::<H264>::default()), h264),
        ("AV1", Box::new(Av1Depacketizer::default()), av1),
    ]
}

#[test]
fn a_frame_without_its_end_in_any_codec_asks_past_the_wait_for_a_packet_then_after_250_and_500_ms_and_every_second() {
    for (codec, depacketizer, [begin, more, end]) in frames_of_three_packets() {
        let mut driven = Driven::new(8, Duration::from_millis(1), depacketizer);
        driven.packet(0, 1, 0, false, &begin);
        driven.packet(10, 2, 0, false, &more);
        driven.look(10);
        // First request waits at least KEY_FRAME_INTERVAL (250 ms) after the last packet, then 250 ms, 500 ms, 1 s.
        assert_eq!(driven.wait_until(4000), vec![260, 510, 1010, 2010, 3010], "{codec}");
        // Its end comes after all: the frame is whole, and what is asked for then is what it needs.
        driven.packet(4100, 3, 0, true, &end);
        driven.look(4100);
        assert!(!driven.worker.unfinished(), "{codec}");
        assert_eq!(driven.count(&driven.worker.counters.packets_lost), 0);
    }
}

#[test]
fn a_picture_whose_lost_end_is_resent_late_goes_out_and_nothing_is_asked_for_after_it() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(Vp9Depacketizer::default()));
    let key = packetize(&[7; 1000], &Layout::chromium(1, 0, 0, true, false), 1100);
    let delta = packetize(&[8; 2900], &Layout::chromium(2, 0, 0, false, false), 1100);
    driven.packet(0, 1, 0, true, &key[0]);
    driven.packet(20, 2, 3000, false, &delta[0]);
    driven.packet(20, 3, 3000, false, &delta[1]);
    driven.look(20);
    assert_eq!(driven.wait_until(400), vec![270]);
    driven.packet(400, 4, 3000, true, &delta[2]);
    driven.look(400);
    assert_eq!(driven.pictures().iter().map(|f| (f.rtp_time, f.key)).collect::<Vec<_>>(), vec![(0, true), (3000, false)]);
    assert_eq!(driven.worker.ask_again_at(), None);
    assert_eq!(driven.asked(), 0);
}

#[test]
fn a_key_picture_is_not_asked_for_again_while_its_packets_still_come() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(Vp9Depacketizer::default()));
    let delta = packetize(&[8; 100], &Layout::chromium(1, 0, 0, false, false), 1100);
    driven.packet(0, 1, 0, true, &delta[0]);
    driven.look(0);
    assert_eq!(driven.asked(), 1);
    // The answer over a slow path: 14 packets, one every 50 ms.
    let key = packetize(&[7; 15_000], &Layout::chromium(2, 0, 0, true, false), 1100);
    assert_eq!(key.len(), 14);
    for (n, payload) in (0u64..).zip(&key) {
        let ms = 100 + 50 * n;
        assert_eq!(driven.wait_until(ms), Vec::<u64>::new());
        driven.packet(ms, 2 + n, 3000, n == 13, payload);
        driven.look(ms);
    }
    assert_eq!(driven.pictures().iter().map(|f| (f.rtp_time, f.key)).collect::<Vec<_>>(), vec![(3000, true)]);
    assert_eq!((driven.asked(), driven.worker.ask_again_at()), (0, None));
}

#[test]
fn nothing_is_asked_for_while_a_long_gap_inside_a_picture_is_being_repaired() {
    // A key picture, then a delta of 60 packets whose middle 50 are lost in an 80 ms blackout, resent
    // two every 10 ms from 21 ms after the first packet behind them. The wait for a single packet ends
    // 91 ms after the last one before the blackout, when none of the 50 was resent yet.
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(Vp9Depacketizer::default()));
    let key = packetize(&[7; 1000], &Layout::chromium(1, 0, 0, true, false), 1100);
    let delta = packetize(&[8; 65_000], &Layout::chromium(2, 0, 0, false, false), 1100);
    let count = delta.len() as u64;
    assert_eq!(count, 60);
    driven.packet(0, 1, 0, true, &key[0]);
    for (ms, came) in [(10, 0..5), (90, 55..60)] {
        for n in came {
            driven.packet(ms, 2 + n, 3000, n + 1 == count, &delta[n as usize]);
        }
        driven.look(ms);
    }
    for pair in 0..25 {
        let ms = 111 + 10 * pair;
        assert_eq!(driven.wait_until(ms), Vec::<u64>::new());
        for n in [5 + 2 * pair, 6 + 2 * pair] {
            driven.packet(ms, 2 + n, 3000, false, &delta[n as usize]);
        }
        driven.look(ms);
    }
    assert_eq!(driven.pictures().iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 3000]);
    assert_eq!((driven.asked(), driven.worker.ask_again_at()), (0, None));
}

#[test]
fn a_sink_nothing_ever_came_for_asks_first_after_a_second() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(OneFramePerPacket));
    // The worker's own start is a little before the test's.
    let start = driven.worker.ask_at - KEY_FRAME_LONGEST_WAIT;
    driven.start = start;
    assert_eq!(driven.wait_until(4000), vec![1000, 1500, 2500, 3500]);
}

#[test]
fn pictures_dropped_while_a_key_picture_is_waited_for_ask_at_most_every_250_ms() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(OneFramePerPacket));
    let mut asked = Vec::new();
    // 20 pictures a second, none of them a key picture.
    for n in 0..20u64 {
        asked.extend(driven.wait_until(50 * n));
        driven.packet(50 * n, n, 4500 * n as u32, false, &[0, END, 1]);
        driven.look(50 * n);
        asked.extend(std::iter::repeat_n(50 * n, driven.asked()));
    }
    assert_eq!(asked, vec![0, 250, 500, 750]);
}

/// A 60 fps VP9 stream of 14-packet pictures where the network pauses for `stall_ms` after `cut`
/// packets of picture 6 and then delivers every packet without loss. Returns `(key_frame_requests,
/// pictures_out, packets_lost)`.
fn stalled_path(rtt: Duration, stall_ms: u64, cut: usize) -> (usize, usize, u64) {
    let mut driven = Driven::new(64, rtt, Box::new(Vp9Depacketizer::default()));
    let (mut seq, mut asked) = (1000, 0);
    let mut late = 0;
    for n in 0..40u64 {
        let packets = packetize(&vec![n as u8; 14 * 1000], &Layout::chromium(n as u16, 0, 0, n == 0, false), 1100);
        let count = packets.len();
        for (k, payload) in packets.iter().enumerate() {
            // Spread over the picture's interval, as a pacer sends them.
            let sent = n * 1000 / 60 + (k * 14 / count) as u64;
            if n == 6 && k == cut {
                late = sent + stall_ms;
            }
            let came = sent.max(late);
            asked += driven.wait_until(came).len();
            driven.packet(came, seq, 1500 * n as u32, k + 1 == count, payload);
            driven.look(came);
            asked += driven.asked();
            seq += 1;
        }
    }
    asked += driven.wait_until(3000).len();
    let lost = driven.count(&driven.worker.counters.packets_lost);
    (asked, driven.pictures().len(), lost)
}

#[test]
fn path_pause_without_packet_loss_does_not_request_key_frame() {
    let mut wrong = Vec::new();
    for rtt in [1u64, 10, 20, 30] {
        for stall in [60u64, 90, 100, 120, 150, 200, 240, 300] {
            let mut asked_in = 0;
            for cut in 0..14 {
                let (asked, pictures, lost) = stalled_path(Duration::from_millis(rtt), stall, cut);
                assert_eq!((pictures, lost), (40, 0));
                asked_in += usize::from(asked > 0);
            }
            if asked_in > 0 && stall <= 240 {
                wrong.push((rtt, stall, asked_in));
            }
        }
    }
    assert!(wrong.is_empty(), "pauses <= 240 ms without packet loss requested key frames: {wrong:?}");
}

#[test]
fn real_worker_does_not_request_key_frame_during_lossless_130_ms_pause() {
    let mut rig = Rig::with(8, Duration::from_millis(10), Box::new(Vp9Depacketizer::default()));
    rig.vp9_picture(0, true, &[0], &[]);
    rig.wait_for(|| rig.count(&rig.counters.frames_received) == 1);
    let sealed = rig.sealer.encrypt(Codec::Vp9, &Source::webcam(), &[9; 5000]).unwrap();
    let packets = packetize(&sealed, &Layout::chromium(2, 0, 0, false, false), 1100);
    let count = packets.len();
    for (k, payload) in packets.into_iter().enumerate() {
        if k == 2 {
            std::thread::sleep(Duration::from_millis(130));
        }
        rig.send_marked(rig.seq, 3000, k + 1 == count, payload);
        rig.seq += 1;
    }
    rig.wait_for(|| rig.count(&rig.counters.frames_received) == 2);
    let asked = rig.asked().0;
    assert_eq!(asked, 0, "lossless 130 ms pause should not trigger a key frame request");
}

#[test]
fn two_losses_without_key_picture_still_retry_after_250_ms() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(OneFramePerPacket));
    let picture = |n: u64| [&[0, if n == 0 { KEY | END } else { END }][..], &plain(n as u8, 0)].concat();
    // Pictures 1 and 3 never arrive; the screen goes still after 4.
    for (seq, ms) in [(0u64, 0u64), (2, 20), (4, 40)] {
        driven.packet(ms, 1000 + seq, 1500 * seq as u32, false, &picture(seq));
        driven.look(ms);
    }
    let asked = driven.wait_until(1500);
    assert_eq!(asked, vec![111, 361, 861]);
}

#[test]
fn a_truncated_frame_failing_auth_after_a_gap_does_not_suppress_key_frame_retries() {
    let keys = Arc::new(Keys::default());
    keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
    let (frames, _frame_rx) = mpsc::sync_channel(8);
    let (commands, command_rx) = mpsc::channel();
    let counters = Arc::new(VideoCounters::default());
    counters.rtt_micros.store(1_000, Ordering::Relaxed);
    let mut worker = Worker::new(WorkerParams {
        sink: SinkId(5),
        codec: RecvCodec::Vp9,
        depacketizer: Box::new(OneFramePerPacket),
        opener: Some(Opener { keys: keys.clone(), sender: SENDER, source: Source::webcam() }),
        frames,
        gate: Arc::new(Mutex::new(true)),
        session: SessionLink { commands, wake: None },
        counters: counters.clone(),
        reports: SenderReports::default(),
        tap: None,
    });
    let mut sealer = Encryptor::new(0, 0);
    sealer.set_key(v1(), 0, &[1; KEY_LEN]);
    let mut stranger = Encryptor::new(0, 500);
    stranger.set_key(v1(), 0, &[2; KEY_LEN]);

    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);

    // Initial good keyframe.
    let good = [&[0, KEY | END][..], &sealer.encrypt(Codec::Vp9, &Source::webcam(), &plain(0, 0)).unwrap()].concat();
    worker.arrived(VideoPacket { seq: 100, rtp_time: 0, marker: true, payload: Arc::from(good), arrival: at(0) });
    worker.drain(at(0)).unwrap();
    worker.ask_again(at(0));

    // Gap (seq 101 lost), then a truncated frame failing Auth (sealed with wrong key here).
    let bad = [&[0, KEY | END][..], &stranger.encrypt(Codec::Vp9, &Source::webcam(), &plain(1, 0)).unwrap()].concat();
    worker.arrived(VideoPacket { seq: 102, rtp_time: 3000, marker: true, payload: Arc::from(bad.clone()), arrival: at(10) });
    worker.drain(at(200)).unwrap();
    worker.ask_again(at(200));
    assert_eq!(counters.decrypt_drops().auth, 1);
    assert!(worker.ask_again_at().is_some(), "single Auth failure after a gap must not suppress PLI retries");

    // Repeated Auth errors interrupted by a gap reset the counter and keep retrying.
    worker.arrived(VideoPacket { seq: 103, rtp_time: 6000, marker: true, payload: Arc::from(bad.clone()), arrival: at(220) });
    worker.drain(at(220)).unwrap();
    assert_eq!(counters.decrypt_drops().auth, 2);
    assert!(worker.ask_again_at().is_some());
    worker.arrived(VideoPacket { seq: 105, rtp_time: 9000, marker: true, payload: Arc::from(bad.clone()), arrival: at(240) });
    worker.drain(at(450)).unwrap();
    assert_eq!(counters.decrypt_drops().auth, 3);
    assert!(worker.ask_again_at().is_some(), "gap between Auth errors must reset the consecutive counter");

    // Three consecutive Auth errors without an intervening gap/ok suppress PLIs.
    for (i, seq) in [106u64, 107, 108].into_iter().enumerate() {
        worker.arrived(VideoPacket { seq, rtp_time: 12000 + 3000 * i as u32, marker: true, payload: Arc::from(bad.clone()), arrival: at(460 + 10 * i as u64) });
        worker.drain(at(460 + 10 * i as u64)).unwrap();
    }
    assert_eq!(worker.ask_again_at(), None, "repeated consecutive Auth errors must suppress PLI retries");
    drop(command_rx);
}

#[test]
fn missing_sender_key_immediately_suppresses_key_frame_retries() {
    let keys = Arc::new(Keys::default());
    let (frames, _frame_rx) = mpsc::sync_channel(8);
    let (commands, _command_rx) = mpsc::channel();
    let counters = Arc::new(VideoCounters::default());
    counters.rtt_micros.store(1_000, Ordering::Relaxed);
    let mut worker = Worker::new(WorkerParams {
        sink: SinkId(5),
        codec: RecvCodec::Vp9,
        depacketizer: Box::new(OneFramePerPacket),
        opener: Some(Opener { keys, sender: SENDER, source: Source::webcam() }),
        frames,
        gate: Arc::new(Mutex::new(true)),
        session: SessionLink { commands, wake: None },
        counters: counters.clone(),
        reports: SenderReports::default(),
        tap: None,
    });
    let mut sealer = Encryptor::new(0, 0);
    sealer.set_key(v1(), 0, &[1; KEY_LEN]);
    let sealed = [&[0, KEY | END][..], &sealer.encrypt(Codec::Vp9, &Source::webcam(), &plain(0, 0)).unwrap()].concat();
    let at = Instant::now();
    worker.arrived(VideoPacket { seq: 1, rtp_time: 0, marker: true, payload: Arc::from(sealed), arrival: at });
    worker.drain(at).unwrap();
    assert_eq!(counters.decrypt_drops().no_key, 1);
    assert_eq!(worker.ask_again_at(), None, "NoKey must immediately suppress PLI retries");
}

#[test]
fn vp9_dangling_delta_after_unfinished_prior_frame_is_never_delivered() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(Vp9Depacketizer::default()));
    // Initial valid keyframe.
    let key = packetize(&[7; 500], &Layout::chromium(1, 0, 0, true, false), 1100);
    driven.packet(0, 1, 0, true, &key[0]);
    driven.look(0);
    assert_eq!(driven.pictures().len(), 1);

    // Start a multi-packet delta frame whose end never arrives.
    let broken = packetize(&[8; 2500], &Layout::chromium(2, 0, 0, false, false), 1100);
    assert!(broken.len() >= 2);
    driven.packet(10, 2, 3000, false, &broken[0]);
    driven.look(10);

    // Single-packet delta frame arrives next (B=1, E=1, marker=true). It must NOT be delivered
    // across the lost prior frame.
    let delta = packetize(&[9; 400], &Layout::chromium(3, 0, 0, false, false), 1100);
    assert_eq!(delta.len(), 1);
    driven.packet(20, 3, 6000, true, &delta[0]);
    driven.look(20);
    assert!(driven.pictures().is_empty(), "dangling delta frame must not be delivered after an unfinished prior frame");
    assert!(driven.asked() >= 1);
}

#[test]
fn vp9_svc_recovery_keyframe_base_layer_is_preserved_after_unfinished_prior_frame() {
    let mut driven = Driven::new(8, Duration::from_millis(1), Box::new(Vp9Depacketizer::default()));
    // Start a multi-packet frame whose end never arrives.
    let broken = packetize(&[1; 2500], &Layout::chromium(1, 0, 0, false, false), 1100);
    assert!(broken.len() >= 2);
    driven.packet(0, 1, 0, false, &broken[0]);
    driven.look(0);

    // A 3-layer SVC recovery keyframe arrives whose base layer S0 fits in a single packet
    // (B=1, E=1, P=0, D=0, marker=false), followed by S1 and S2 (marker=true).
    let s0 = packetize(&[10; 400], &Layout::chromium(2, 0, 0, true, true), 1100);
    let s1 = packetize(&[11; 400], &Layout::chromium(2, 1, 0, true, false), 1100);
    let s2 = packetize(&[12; 400], &Layout::chromium(2, 2, 0, true, false), 1100);
    assert_eq!((s0.len(), s1.len(), s2.len()), (1, 1, 1));
    driven.packet(10, 2, 3000, false, &s0[0]);
    driven.packet(10, 3, 3000, false, &s1[0]);
    driven.packet(10, 4, 3000, true, &s2[0]);
    driven.look(10);

    let got = driven.pictures();
    assert_eq!(got.len(), 1, "3-layer SVC recovery keyframe must be preserved after an unfinished prior frame");
    assert!(got[0].key);
    assert_eq!(got[0].layers.iter().map(|l| l.spatial).collect::<Vec<_>>(), vec![0, 1, 2]);
}
