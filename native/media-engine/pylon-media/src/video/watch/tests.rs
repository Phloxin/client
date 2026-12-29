// A call's watched video on a device in memory: the test clips' pictures in as the receive session
// hands them out, presented to an output of the test's own; the device's opening, its deadline and
// its loss; the notices turned into what the owner acts on; the rows. No GPU is opened.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

use super::*;
use crate::{
    LayerSpan, PlayedClocks, SenderReports,
    video::{
        decode::CodecSupport,
        present::PresentedFrame,
    },
};

/// Longer than anything here takes: a wait that runs out is a failure.
const WAIT: Duration = Duration::from_secs(5);

/// Every codec decoded in software, and surfaces made.
fn in_software() -> DecodeProbe {
    let software = |codec| CodecSupport { codec, hardware: false, software: true };
    DecodeProbe { decode: vec![software(RecvCodec::H264), software(RecvCodec::H264High), software(RecvCodec::Vp9), software(RecvCodec::Av1)], surfaces: true }
}

/// An output that hands every picture presented to the test, and every sink removed.
struct Forward {
    pictures: mpsc::Sender<PresentedFrame>,
    removed: mpsc::Sender<SinkId>,
}

impl FrameOutput<DecodedFrame> for Forward {
    fn present(&mut self, frame: PresentedFrame) {
        let _ = self.pictures.send(frame);
    }

    fn sink_removed(&mut self, sink: SinkId) {
        let _ = self.removed.send(sink);
    }
}

/// A call's watched video whose device is a device in memory, with its ends: the notices, the
/// pictures presented, the sinks removed, and how many times the device was opened.
struct Rig {
    video: WatchedVideo,
    notices: Receiver<WatchNotice>,
    presented: Receiver<PresentedFrame>,
    removed: Receiver<SinkId>,
    opened: Arc<AtomicUsize>,
    /// The device in memory last opened.
    device: Arc<std::sync::Mutex<Option<GpuDevice>>>,
}

fn rig_with(decodes: DecodeProbe, open: impl Fn(usize) -> Result<GpuDevice, DecodeFailure> + Send + Sync + 'static, deadline: Duration) -> Rig {
    let (pictures, presented) = mpsc::channel();
    let (removed_tx, removed) = mpsc::channel();
    let sync = SyncInputs { played: PlayedClocks::new(2), reports: SenderReports::default() };
    let params = WatchParams { decodes, layout: SurfaceLayout::DriverDefault, adapter: DecodeAdapter::System, sync, epoch: Instant::now() };
    let (video, notices) = WatchedVideo::start(params, Box::new(Forward { pictures, removed: removed_tx })).unwrap();
    let opened = Arc::new(AtomicUsize::new(0));
    let device = Arc::new(std::sync::Mutex::new(None));
    let (count, last) = (opened.clone(), device.clone());
    let opener: DeviceOpener = Arc::new(move || {
        let n = count.fetch_add(1, Ordering::SeqCst);
        let made = open(n);
        if let Ok(device) = &made {
            *last.lock().unwrap() = Some(device.clone());
        }
        made
    });
    Rig { video: video.with_opener(opener, deadline), notices, presented, removed, opened, device }
}

fn rig() -> Rig {
    rig_with(in_software(), |_| Ok(GpuDevice::memory(SurfaceLayout::DriverDefault)), WAIT)
}

/// The frames of an IVF file.
fn ivf(name: &str) -> Vec<Vec<u8>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/video").join(name);
    let file = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let header_len = u16::from_le_bytes([file[6], file[7]]) as usize;
    let mut frames = Vec::new();
    let mut at = header_len;
    while at < file.len() {
        let size = u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        frames.push(file[at + 12..at + 12 + size].to_vec());
        at += 12 + size;
    }
    frames
}

/// A picture of the VP9 test clip, which has key frames at frame 0 and frame 30, as the receive
/// session hands it out for `sink`.
fn picture(sink: SinkId, n: usize, data: &[u8]) -> ReceivedFrame {
    let now = Instant::now();
    let layers = vec![LayerSpan { spatial: 0, range: 0..data.len() }];
    ReceivedFrame { sink, codec: RecvCodec::Vp9, key: n.is_multiple_of(30), rtp_time: n as u32 * 3000, capture_time: None, arrival: now, complete: now, layers, data: data.to_vec() }
}

/// A watched VP9 webcam of client 7, and where its pictures are fed in.
fn webcam(id: u64) -> (WatchedSink, SyncSender<ReceivedFrame>) {
    let (frames_tx, frames) = mpsc::sync_channel(64);
    let sink = WatchedSink { id: SinkId(id), codec: RecvCodec::Vp9, spatial_layers: 1, frames, kind: VideoKind::Webcam, client: 7, stream_key: None };
    (sink, frames_tx)
}

/// The next notice the stages tell that `keep` keeps, turned into what the owner acts on.
fn next_event(rig: &mut Rig, keep: impl Fn(&VideoEvent) -> bool) -> VideoEvent {
    let until = Instant::now() + WAIT;
    loop {
        let notice = rig.notices.recv_timeout(until.saturating_duration_since(Instant::now())).expect("a notice");
        if let Some(event) = rig.video.notice(notice, None)
            && keep(&event)
        {
            return event;
        }
    }
}

fn audio(id: u64, client: u64, kind: AudioKind, stream_key: Option<&str>) -> AudioView<'_> {
    AudioView { id: SinkId(id), client, kind, stream_key }
}

#[test]
fn a_share_follows_the_sound_of_its_own_client_and_stream_key_only() {
    assert_eq!(follow_of(VideoKind::Stream, 7, Some("7:1:screen"), &[]), Follow::Own);
    let others = [
        audio(1, 7, AudioKind::StreamAudio, Some("7:2:screen")),
        audio(2, 8, AudioKind::StreamAudio, Some("7:1:screen")),
        audio(3, 7, AudioKind::Microphone, None),
    ];
    assert_eq!(follow_of(VideoKind::Stream, 7, Some("7:1:screen"), &others), Follow::Own);
    let mut all = others.to_vec();
    all.push(audio(4, 7, AudioKind::StreamAudio, Some("7:1:screen")));
    assert_eq!(follow_of(VideoKind::Stream, 7, Some("7:1:screen"), &all), Follow::Sound { audio: SinkId(4) });
}

#[test]
fn a_webcam_follows_its_owners_newest_microphone_sink_and_never_a_shares_sound() {
    assert_eq!(follow_of(VideoKind::Webcam, 7, None, &[audio(1, 7, AudioKind::StreamAudio, Some("k"))]), Follow::Own);
    let mics = [
        audio(1, 7, AudioKind::Microphone, None),
        audio(2, 8, AudioKind::Microphone, None),
        audio(3, 7, AudioKind::Microphone, None),
        audio(4, 8, AudioKind::Microphone, None),
    ];
    assert_eq!(follow_of(VideoKind::Webcam, 7, None, &mics), Follow::Voice { mic: SinkId(3) });
    assert_eq!(follow_of(VideoKind::Webcam, 7, None, &mics[..2]), Follow::Voice { mic: SinkId(1) });
}

#[test]
fn a_codec_is_decoded_as_the_probe_said_and_spatial_layers_only_in_software() {
    let support = |codec, hardware, software| CodecSupport { codec, hardware, software };
    let decodes = DecodeProbe {
        decode: vec![support(RecvCodec::H264, true, true), support(RecvCodec::Vp9, true, false), support(RecvCodec::Av1, false, true)],
        surfaces: true,
    };
    assert_eq!(decodable(&decodes, RecvCodec::H264, 1), Ok(true));
    assert_eq!(decodable(&decodes, RecvCodec::Av1, 1), Ok(false));
    assert_eq!(decodable(&decodes, RecvCodec::Vp9, 1), Ok(true));
    // VP9 in layers needs software, which this one lacks.
    assert_eq!(decodable(&decodes, RecvCodec::Vp9, 3), Err("VP9 is not decoded here".into()));
    assert_eq!(decodable(&decodes, RecvCodec::H264High, 1), Err("H264High is not decoded here".into()));
    // Every picture goes out in a surface: none can without one.
    let no_surfaces = DecodeProbe { surfaces: false, ..decodes };
    assert!(decodable(&no_surfaces, RecvCodec::Av1, 1).unwrap_err().contains("surface"));
}

#[test]
fn a_clip_watched_is_presented_once_each_in_order_and_its_row_joins_decoding_and_presenting() {
    let mut rig = rig();
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (sink, frames) = webcam(3);
    rig.video.add(sink, &[audio(1, 7, AudioKind::Microphone, None)]).unwrap();
    // One picture at a time, each fed once the one before it was presented: none waits behind a
    // newer one, so none may be dropped.
    let mut last = None;
    for (n, data) in packets.iter().enumerate() {
        frames.send(picture(SinkId(3), n, data)).unwrap();
        let shown = rig.presented.recv_timeout(WAIT).expect("the picture presented");
        assert_eq!((shown.picture.sink, shown.picture.rtp_time), (SinkId(3), n as u32 * 3000), "picture {n} presented in its turn");
        if let Some(frame) = last {
            assert!(shown.frame > frame, "picture {n}");
        }
        last = Some(shown.frame);
    }
    assert!(rig.presented.recv_timeout(Duration::from_millis(100)).is_err(), "no picture presented twice");
    let opened = next_event(&mut rig, |event| matches!(event, VideoEvent::Opened { .. }));
    assert_eq!(opened, VideoEvent::Opened { sink: SinkId(3), codec: RecvCodec::Vp9, decoder: DecoderInfo { name: "vp9".into(), hardware: false } });
    let rows = rig.video.rows(None);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!((row.sink, row.kind, row.codec, row.follows, row.follows_sink), (SinkId(3), VideoKind::Webcam, RecvCodec::Vp9, "voice", Some(SinkId(1))));
    assert_eq!((row.decoder.as_deref(), row.hardware, row.failed), (Some("vp9"), Some(false), None));
    assert_eq!((row.frames_decoded, row.frames_presented), (packets.len() as u64, packets.len() as u64));
    assert_eq!(row.frames_dropped, FramesDropped::default());
    assert_eq!((row.width, row.height), (Some(320), Some(180)));
    assert_eq!(row.surfaces_held, 0, "every presented picture was let go: its surface is back");
    assert_eq!(rig.opened.load(Ordering::SeqCst), 1);
    let json = serde_json::to_value(row).unwrap();
    assert_eq!((json["kind"].clone(), json["client"].clone(), json["failed"].clone()), (serde_json::json!("webcam"), serde_json::json!("7"), serde_json::Value::Null));
    assert!(rig.video.remove(SinkId(3), None).is_some());
    assert_eq!(rig.removed.recv_timeout(WAIT), Ok(SinkId(3)), "the output is told the sink went");
    assert!(rig.video.remove(SinkId(3), None).is_none() && rig.video.rows(None).is_empty());
    rig.video.close();
}

#[test]
fn every_sink_of_the_call_shares_one_device_opened_at_the_first() {
    let mut rig = rig();
    let (first, _a) = webcam(3);
    let (second, _b) = webcam(4);
    assert_eq!(rig.opened.load(Ordering::SeqCst), 0, "nothing is opened before a sink");
    rig.video.add(first, &[]).unwrap();
    rig.video.add(second, &[]).unwrap();
    assert_eq!(rig.opened.load(Ordering::SeqCst), 1);
    let (again, _c) = webcam(4);
    assert!(rig.video.add(again, &[]).unwrap_err().contains("watched already"));
    rig.video.close();
}

#[test]
fn a_device_open_that_times_out_is_remembered_and_later_sinks_are_refused_without_another_open() {
    // The open is held until the test ends, so it cannot come back before its deadline however
    // the threads are scheduled.
    let (release, held) = mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let mut rig = rig_with(
        in_software(),
        move |_| {
            let _ = held.lock().unwrap().recv();
            Ok(GpuDevice::memory(SurfaceLayout::DriverDefault))
        },
        Duration::from_millis(50),
    );
    let (first, _a) = webcam(3);
    let refused = rig.video.add(first, &[]).unwrap_err();
    assert!(refused.contains("did not open within 50 ms"), "{refused}");
    let (second, _b) = webcam(4);
    assert_eq!(rig.video.add(second, &[]), Err(refused));
    assert_eq!(rig.opened.load(Ordering::SeqCst), 1, "no second open is tried");
    assert!(!rig.video.has(SinkId(3)) && !rig.video.has(SinkId(4)));
    rig.video.close();
    drop(release);
}

#[test]
fn a_device_open_that_fails_is_not_remembered_and_the_next_sink_tries_again() {
    let mut rig = rig_with(
        in_software(),
        |n| if n == 0 { Err(DecodeFailure::Surfaces("no VA display".into())) } else { Ok(GpuDevice::memory(SurfaceLayout::DriverDefault)) },
        WAIT,
    );
    let (first, _a) = webcam(3);
    assert_eq!(rig.video.add(first, &[]), Err("no VA display".into()));
    let (second, _b) = webcam(4);
    rig.video.add(second, &[]).unwrap();
    assert_eq!(rig.opened.load(Ordering::SeqCst), 2);
    rig.video.close();
}

#[test]
fn a_codec_not_decoded_here_is_refused_before_the_device_is_opened() {
    let mut rig = rig_with(DecodeProbe { decode: Vec::new(), surfaces: true }, |_| Ok(GpuDevice::memory(SurfaceLayout::DriverDefault)), WAIT);
    let (sink, _frames) = webcam(3);
    assert_eq!(rig.video.add(sink, &[]), Err("VP9 is not decoded here".into()));
    assert_eq!(rig.opened.load(Ordering::SeqCst), 0);
    rig.video.close();
}

#[test]
fn a_lost_device_is_dropped_and_the_next_sink_opens_a_new_one() {
    let mut rig = rig();
    let (first, _a) = webcam(3);
    rig.video.add(first, &[]).unwrap();
    rig.device.lock().unwrap().as_ref().unwrap().make_lost();
    // The sink on it fails for want of surfaces; the device goes with that failure.
    assert!(rig.video.notice(rig.video.told(DecodeNotice::Failed { sink: SinkId(3), failure: DecodeFailure::Surfaces("the device was made lost".into()) }), None).is_some());
    assert!(rig.video.device.is_none(), "a lost device is not kept");
    let (second, _b) = webcam(4);
    rig.video.add(second, &[]).unwrap();
    assert_eq!(rig.opened.load(Ordering::SeqCst), 2);
    // And one found lost when the next sink comes.
    rig.device.lock().unwrap().as_ref().unwrap().make_lost();
    let (third, _c) = webcam(5);
    rig.video.add(third, &[]).unwrap();
    assert_eq!(rig.opened.load(Ordering::SeqCst), 3);
    rig.video.close();
}

#[test]
fn a_decoder_waiting_for_a_key_picture_asks_for_one_and_a_failed_sink_asks_for_nothing() {
    let mut rig = rig();
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (sink, frames) = webcam(3);
    rig.video.add(sink, &[]).unwrap();
    // A picture that is not a key picture, first: the decoder cannot start there.
    frames.send(picture(SinkId(3), 1, &packets[1])).unwrap();
    assert_eq!(next_event(&mut rig, |_| true), VideoEvent::KeyFrameWanted(SinkId(3)));
    rig.video.test_fail(SinkId(3), TestFailure::Sink).unwrap();
    let failed = next_event(&mut rig, |event| matches!(event, VideoEvent::Failed { .. }));
    assert!(matches!(failed, VideoEvent::Failed { sink: SinkId(3), reason: SinkFailure::Internal, .. }), "{failed:?}");
    assert_eq!(rig.removed.recv_timeout(WAIT), Ok(SinkId(3)), "the output is told the sink went");
    assert_eq!(rig.video.notice(rig.video.told(DecodeNotice::KeyFrameWanted(SinkId(3))), None), None);
    assert_eq!(rig.video.notice(rig.video.told(DecodeNotice::Failed { sink: SinkId(3), failure: DecodeFailure::Internal("again".into()) }), None), None, "a sink fails once");
    assert!(rig.video.test_fail(SinkId(3), TestFailure::Sink).unwrap_err().contains("failed already"));
    rig.video.close();
}

/// The receive session's counters of `sink` at `ms` since it opened.
fn received(sink: SinkId, ms: u64, frames: u64, bytes: u64) -> RecvStats {
    let row = VideoSinkStats {
        sink,
        codec: RecvCodec::Vp9,
        packets: frames * 3,
        bytes,
        packets_lost: 2,
        loss_fraction: Some(0.01),
        nacks: 4,
        plis: 1,
        key_frames: 1,
        decrypt_drops: DecryptDrops::default(),
        frames_received: frames,
        frames_dropped_incomplete: 5,
        frames_dropped_behind: 6,
        failed: None,
    };
    RecvStats { ms_since_open: ms, video_sinks: vec![row], ..RecvStats::default() }
}

#[test]
fn a_failed_sinks_row_keeps_its_counters_says_its_reason_and_drops_its_rates() {
    let mut rig = rig();
    let (sink, _frames) = webcam(3);
    rig.video.add(sink, &[]).unwrap();
    rig.video.received(&received(SinkId(3), 1000, 30, 30_000));
    let second = received(SinkId(3), 2000, 90, 90_000);
    rig.video.received(&second);
    let live = rig.video.rows(Some(&second)).remove(0);
    assert_eq!((live.frames_received, live.packets, live.received_fps, live.bitrate_bps), (90, 270, 60.0, 480_000));
    assert_eq!((live.frames_dropped.incomplete, live.frames_dropped.behind, live.nacks, live.plis), (5, 6, 4, 1));
    let event = rig.video.receive_failed(SinkId(3), VideoSinkFailure::Stream, "a refused packet".into(), Some(&second));
    assert_eq!(event, Some(VideoEvent::Failed { sink: SinkId(3), reason: SinkFailure::Stream, message: "a refused packet".into() }));
    let row = rig.video.rows(Some(&received(SinkId(3), 3000, 150, 150_000))).remove(0);
    assert_eq!((row.failed, row.frames_received, row.packets), (Some(SinkFailure::Stream), 90, 270), "frozen at the failure");
    assert_eq!((row.received_fps, row.bitrate_bps, row.surfaces_held, row.sync_offset_ms), (0.0, 0, 0, None));
    assert_eq!(serde_json::to_value(&row).unwrap()["failed"], "stream");
    assert!(rig.video.has(SinkId(3)), "kept until its owner removes it");
    rig.video.close();
}

#[test]
fn what_each_sink_follows_is_kept_right_as_audio_sinks_come_and_go() {
    let mut rig = rig();
    let (stream_sink, _a) = webcam(10);
    let share = WatchedSink { kind: VideoKind::Stream, stream_key: Some("7:1:screen".into()), ..stream_sink };
    let (webcam_sink, _b) = webcam(11);
    let (failing, _c) = webcam(12);
    rig.video.add(share, &[]).unwrap();
    rig.video.add(webcam_sink, &[]).unwrap();
    rig.video.add(failing, &[]).unwrap();
    rig.video.receive_failed(SinkId(12), VideoSinkFailure::Internal, "gone".into(), None).unwrap();
    let follows = |video: &mut WatchedVideo| video.rows(None).iter().map(|row| (row.follows, row.follows_sink)).collect::<Vec<_>>();

    let mut sounds = vec![audio(1, 7, AudioKind::Microphone, None)];
    rig.video.refollow(&sounds);
    assert_eq!(follows(&mut rig.video), [("own", None), ("voice", Some(SinkId(1))), ("own", None)]);
    // The share's sound comes: the share is held to it, and holds it.
    sounds.push(audio(2, 7, AudioKind::StreamAudio, Some("7:1:screen")));
    rig.video.refollow(&sounds);
    assert_eq!(follows(&mut rig.video)[0], ("sound", Some(SinkId(2))));
    assert!(rig.video.holds(SinkId(2)) && !rig.video.holds(SinkId(1)));
    // The owner's microphone replaced: the newer one.
    sounds.push(audio(3, 7, AudioKind::Microphone, None));
    sounds.retain(|a| a.id != SinkId(1));
    rig.video.refollow(&sounds);
    assert_eq!(follows(&mut rig.video)[1], ("voice", Some(SinkId(3))));
    // Both go: each on its own timing again; a failed sink is never told.
    rig.video.refollow(&[]);
    assert_eq!(follows(&mut rig.video), [("own", None), ("own", None), ("own", None)]);
    assert!(!rig.video.holds(SinkId(2)));
    rig.video.close();
}

#[test]
fn after_close_nothing_more_is_added() {
    let mut rig = rig();
    let (first, _a) = webcam(3);
    rig.video.add(first, &[]).unwrap();
    rig.video.close();
    assert!(!rig.video.has(SinkId(3)));
    let (second, _b) = webcam(4);
    assert_eq!(rig.video.add(second, &[]), Err("the presenter has stopped".into()));
}

#[test]
fn adding_a_sink_after_close_does_not_open_a_gpu_device() {
    let mut rig = rig();
    rig.video.close();
    let (sink, _frames) = webcam(3);
    assert_eq!(rig.video.add(sink, &[]), Err("the presenter has stopped".into()));
    assert_eq!(rig.opened.load(Ordering::SeqCst), 0, "a closed watcher must not open a GPU device");
    assert!(rig.video.device.is_none(), "no device left inside a closed watcher");
}

#[test]
fn close_disconnects_the_notices_channel_and_drops_the_gpu_device() {
    let mut rig = rig();
    let (sink, _frames) = webcam(3);
    rig.video.add(sink, &[]).unwrap();
    rig.video.close();
    let disconnected = matches!(
        rig.notices.recv_timeout(Duration::from_millis(200)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(
        (rig.video.device.is_none(), disconnected),
        (true, true),
        "close must drop the GPU device and disconnect the notices channel"
    );
}

#[test]
fn a_stuck_presenter_does_not_zero_live_presented_counts_or_clobber_a_failing_sinks_row() {
    struct BlockingOutput {
        presented: mpsc::Sender<PresentedFrame>,
        blocked: mpsc::Sender<()>,
        unblock: mpsc::Receiver<()>,
        block_on_second: bool,
        count: usize,
    }

    impl FrameOutput<DecodedFrame> for BlockingOutput {
        fn present(&mut self, frame: PresentedFrame) {
            self.count += 1;
            if self.block_on_second && self.count == 2 {
                let _ = self.blocked.send(());
                let _ = self.unblock.recv();
            }
            let _ = self.presented.send(frame);
        }

        fn sink_removed(&mut self, _sink: SinkId) {}
    }

    struct UnblockOnDrop(Option<mpsc::Sender<()>>);
    impl Drop for UnblockOnDrop {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    let (presented_tx, presented_rx) = mpsc::channel();
    let (blocked_tx, blocked_rx) = mpsc::channel();
    let (unblock_tx, unblock_rx) = mpsc::channel();
    let sync = SyncInputs { played: PlayedClocks::new(2), reports: SenderReports::default() };
    let params = WatchParams {
        decodes: in_software(),
        layout: SurfaceLayout::DriverDefault,
        adapter: DecodeAdapter::System,
        sync,
        epoch: Instant::now(),
    };
    let output = BlockingOutput {
        presented: presented_tx,
        blocked: blocked_tx,
        unblock: unblock_rx,
        block_on_second: true,
        count: 0,
    };
    let (video, _notices) = WatchedVideo::start(params, Box::new(output)).unwrap();
    let mut video = video.with_opener(Arc::new(|| Ok(GpuDevice::memory(SurfaceLayout::DriverDefault))), WAIT);
    // Declared after `video` so it drops BEFORE `video`, unblocking the presenter before `Drop`.
    let _guard = UnblockOnDrop(Some(unblock_tx));

    let packets = ivf("vp9-profile0-320x180.ivf");
    let (sink, frames) = webcam(3);
    video.add(sink, &[]).unwrap();

    frames.send(picture(SinkId(3), 0, &packets[0])).unwrap();
    let _ = presented_rx.recv_timeout(WAIT).expect("first picture presented");
    let live = video.rows(None);
    assert_eq!((live[0].frames_presented, live[0].width, live[0].height), (1, Some(320), Some(180)));

    // Block the presenter thread on the second picture, past its 250 ms command deadline.
    frames.send(picture(SinkId(3), 1, &packets[1])).unwrap();
    blocked_rx.recv_timeout(WAIT).expect("presenter blocked in output");

    let while_stuck = video.rows(None);
    let _ = video.receive_failed(SinkId(3), VideoSinkFailure::Internal, "stream died".into(), None);
    let after_fail = video.rows(None);

    assert_eq!(
        (
            (while_stuck[0].frames_presented, while_stuck[0].width, while_stuck[0].height),
            (after_fail[0].frames_presented, after_fail[0].width, after_fail[0].height),
        ),
        ((1, Some(320), Some(180)), (1, Some(320), Some(180))),
        "a stuck presenter must not zero live presented counts or clobber a failing sink's frozen row"
    );
}

#[test]
fn a_stale_notice_from_a_removed_sink_does_not_fail_a_new_sink_with_the_same_id() {
    let mut rig = rig();
    let (old_sink, _old_frames) = webcam(3);
    rig.video.add(old_sink, &[]).unwrap();
    rig.video.test_fail(SinkId(3), TestFailure::Sink).unwrap();
    // Wait until the old stage has queued its failure notice, without delivering it yet.
    let stale = rig.notices.recv_timeout(WAIT).expect("stale notice from old sink");
    assert!(matches!(stale.notice, DecodeNotice::Failed { sink: SinkId(3), .. }));

    assert!(rig.video.remove(SinkId(3), None).is_some());
    let (new_sink, _new_frames) = webcam(3);
    rig.video.add(new_sink, &[]).unwrap();

    // Delivering the old sink's queued notice must not fail the newly added sink.
    let event = rig.video.notice(stale, None);
    assert_eq!(event, None, "a stale notice from the removed sink must be ignored");
    assert_eq!(rig.video.rows(None)[0].failed, None, "the new sink stays live");
    rig.video.close();
}

#[test]
fn the_first_interval_reports_nonzero_received_and_decoded_rates_when_pictures_arrived() {
    let mut rig = rig();
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (sink, frames) = webcam(3);
    rig.video.add(sink, &[]).unwrap();
    for (n, data) in packets.iter().take(5).enumerate() {
        frames.send(picture(SinkId(3), n, data)).unwrap();
        let _ = rig.presented.recv_timeout(WAIT).expect("picture presented");
    }
    let first = received(SinkId(3), 1000, 5, 50_000);
    rig.video.received(&first);
    let row = rig.video.rows(Some(&first)).remove(0);
    assert_eq!(
        (row.presented_fps > 0.0, row.decoded_fps > 0.0, row.received_fps > 0.0, row.bitrate_bps > 0),
        (true, true, true, true),
        "first interval rates: presented_fps={}, decoded_fps={}, received_fps={}, bitrate_bps={}",
        row.presented_fps,
        row.decoded_fps,
        row.received_fps,
        row.bitrate_bps
    );
    rig.video.close();
}

#[test]
fn a_removed_sinks_last_row_has_every_picture_handed_out_and_the_receive_counters_given() {
    let mut rig = rig();
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (sink, frames) = webcam(3);
    rig.video.add(sink, &[]).unwrap();
    for (n, data) in packets.iter().enumerate().take(2) {
        frames.send(picture(SinkId(3), n, data)).unwrap();
        rig.presented.recv_timeout(WAIT).expect("the picture presented");
    }
    let second = received(SinkId(3), 1000, 2, 2_000);
    rig.video.received(&second);
    let taken = rig.video.rows(Some(&second)).remove(0);
    assert_eq!((taken.frames_received, taken.frames_decoded, taken.frames_presented), (2, 2, 2));
    // Three more before the next second's row: the sink goes with them.
    for (n, data) in packets.iter().enumerate().take(5).skip(2) {
        frames.send(picture(SinkId(3), n, data)).unwrap();
        rig.presented.recv_timeout(WAIT).expect("the picture presented");
    }
    // The receive session's counters now, as its owner reads them before removing the sink.
    let now = received(SinkId(3), 1_400, 5, 5_000).video_sinks.remove(0);
    let last = rig.video.remove(SinkId(3), Some(&now)).expect("its last row");
    assert_eq!((last.frames_received, last.frames_decoded, last.frames_presented), (5, 5, 5));
    assert_eq!(
        (last.received_fps, last.bitrate_bps, last.decoded_fps, last.presented_fps),
        (taken.received_fps, taken.bitrate_bps, taken.decoded_fps, taken.presented_fps),
        "a part of a second gives no rate: those of the last row stay"
    );
    assert_eq!(rig.removed.recv_timeout(WAIT), Ok(SinkId(3)), "the output is told the sink went");
    rig.video.close();
}

#[test]
fn a_sink_removed_without_the_receive_counters_now_hands_back_its_last_row_as_it_was() {
    let mut rig = rig();
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (sink, frames) = webcam(3);
    rig.video.add(sink, &[]).unwrap();
    frames.send(picture(SinkId(3), 0, &packets[0])).unwrap();
    rig.presented.recv_timeout(WAIT).expect("the picture presented");
    let second = received(SinkId(3), 1000, 1, 1_000);
    let taken = rig.video.rows(Some(&second)).remove(0);
    frames.send(picture(SinkId(3), 1, &packets[1])).unwrap();
    rig.presented.recv_timeout(WAIT).expect("the picture presented");
    // Its receive counters of then are not joined with its decode and presented counters of now.
    assert_eq!(rig.video.remove(SinkId(3), None), Some(taken));
    rig.video.close();
}

#[test]
fn a_sink_that_failed_after_its_last_row_hands_back_its_failed_row_when_removed() {
    let mut rig = rig();
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (sink, frames) = webcam(3);
    rig.video.add(sink, &[]).unwrap();
    rig.video.rows(None);
    frames.send(picture(SinkId(3), 0, &packets[0])).unwrap();
    rig.presented.recv_timeout(WAIT).expect("the picture presented");
    assert!(rig.video.receive_failed(SinkId(3), VideoSinkFailure::Stream, "a refused packet".into(), None).is_some());
    let last = rig.video.remove(SinkId(3), None).expect("its last row");
    assert_eq!((last.failed, last.frames_presented, last.frames_decoded), (Some(SinkFailure::Stream), 1, 1));
    rig.video.close();
}

#[cfg(target_os = "linux")]
#[test]
fn a_device_that_does_not_open_on_the_adapter_named_says_why() {
    let error = open_error_within(SurfaceLayout::DriverDefault, &DecodeAdapter::Named("/dev/dri/no-such-render-node".into()), WAIT);
    assert!(error.as_deref().is_some_and(|error| !error.is_empty()), "{error:?}");
}
