// A video sink's worker on its own, without a session or a network: packets handed to it as the
// session's thread hands them, a depacketizer that makes one layer frame of each packet (so
// pictures of several spatial layers can be made as a VP9 webcam sends them), and the commands
// it sends the session read back.

use std::sync::mpsc::{self, Receiver, SyncSender};

use pylon_e2ee::{Codec, Encryptor, Format};

use super::*;
use super::vp9::{Vp9Depacketizer, testing::{Layout, packetize}};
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
}

impl Rig {
    /// A short round trip, so a gap is given up within the shortest repair window.
    fn new(queue: usize) -> Rig {
        Rig::with(queue, Duration::from_micros(1), Box::new(OneFramePerPacket))
    }

    fn with(queue: usize, rtt: Duration, depacketizer: Box<dyn Depacketizer>) -> Rig {
        let keys = Arc::new(Keys::default());
        keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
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
                opener: Some(Opener { keys, sender: SENDER, source: Source::webcam() }),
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
        Rig { packets: Some(packets), frames: frame_rx, commands: command_rx, counters, gate, sealer, seq: 1000, worker: Some(worker) }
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
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0]);
    assert_eq!(rig.asked(), (0, vec![]), "nothing asked while frames do not open");
    // Picture 2 opens: dropped (it needs picture 1), and a key frame is asked for.
    rig.layer(6000, 0, 0, &plain(2, 0), None);
    rig.layer(6000, 1, END, &plain(2, 1), None);
    assert!(rig.pictures().is_empty());
    assert_eq!(rig.asked(), (1, vec![]));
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
    assert!(rig.pictures().is_empty());
    // Asked once: the second drop is inside the interval.
    assert_eq!(rig.asked(), (1, vec![]));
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
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0]);
    assert_eq!(rig.count(&rig.counters.packets_lost), 1);
    assert_eq!(rig.asked().0, 1);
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
fn a_gap_repaired_at_60_pictures_a_second_with_a_100_ms_round_trip_is_delivered_whole_and_asks_for_no_key_frame() {
    let mut rig = Rig::with(VIDEO_FRAME_QUEUE, Duration::from_millis(100), Box::new(OneFramePerPacket));
    let tick = 1500;
    rig.layer(0, 0, KEY | END, &plain(0, 0), None);
    // Picture 1's packet lost on its way. Its repair comes a round trip and a NACK tick after the
    // loss shows, some 130 ms: 8 pictures later at 60 a second, all of them held behind it.
    let lost_seq = rig.seq;
    let repair = [&[0, END][..], &rig.sealer.encrypt(Codec::Vp9, &Source::webcam(), &plain(1, 0)).unwrap()].concat();
    rig.seq += 1;
    for n in 2..10u8 {
        rig.layer(tick * u32::from(n), 0, END, &plain(n, 0), None);
    }
    rig.send(lost_seq, tick, repair);
    for n in 10..12u8 {
        rig.layer(tick * u32::from(n), 0, END, &plain(n, 0), None);
    }
    // The consumer takes nothing until all of it is out: the queue's four and eight more.
    rig.wait_for(|| rig.count(&rig.counters.frames_received) >= VIDEO_FRAME_QUEUE as u64);
    let got = rig.pictures();
    assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), (0..12).map(|n| tick * n).collect::<Vec<_>>());
    assert!(got.iter().enumerate().all(|(n, f)| f.data == plain(n as u8, 0)));
    assert_eq!(rig.asked(), (0, vec![]));
    let c = &rig.counters;
    assert_eq!(
        (rig.count(&c.packets_lost), rig.count(&c.frames_dropped_incomplete), rig.count(&c.frames_dropped_behind), rig.count(&c.frames_received)),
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
    assert_eq!(rig.pictures().len(), 1);
    assert_eq!(rig.asked().0, 1);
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
