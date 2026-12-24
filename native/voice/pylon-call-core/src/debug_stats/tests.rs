use pylon_media::{AudioStats, DecryptDrops, RecvCodec, video::watch::VideoKind};

use super::*;

const ME: u64 = 1;
const MIA: u64 = 2;

fn tile(client: u64, source: VideoSource) -> TileKey {
    TileKey {
        client: client.into(),
        source,
    }
}

fn row(sink: u64) -> WatchedRow {
    WatchedRow {
        sink: SinkId(sink),
        kind: VideoKind::Stream,
        client: MIA,
        stream_key: None,
        codec: RecvCodec::H264,
        follows: "sound",
        follows_sink: None,
        decoder: Some("VAAPI".into()),
        hardware: Some(true),
        failed: None,
        width: Some(1920),
        height: Some(1080),
        packets: 1000,
        bytes: 1_000_000,
        bitrate_bps: 6_000_000,
        packets_lost: 5,
        loss_fraction: Some(0.25),
        nacks: 6,
        plis: 7,
        key_frames: 8,
        decrypt_drops: DecryptDrops::default(),
        frames_received: 600,
        frames_decoded: 590,
        frames_presented: 580,
        frames_dropped: Default::default(),
        received_fps: 60.0,
        decoded_fps: 59.5,
        presented_fps: 59.0,
        jitter_ms: 1.5,
        buffer_delay_ms: Some(40.0),
        decode_ms_median: Some(2.5),
        decode_ms_max: Some(9.0),
        sync_offset_ms: Some(-3.0),
        surfaces_held: 2,
    }
}

fn sounds(at_ms: u64, sinks: &[(u64, bool, u64)]) -> DebugNews {
    let stats = RecvStats {
        ms_since_open: at_ms,
        sinks: sinks
            .iter()
            .map(|&(sink, _, bytes)| SinkStats {
                sink: SinkId(sink),
                packets: 50,
                bytes,
                loss_fraction: Some(0.5),
                nacks: 4,
                decrypt_drops: DecryptDrops::default(),
            })
            .collect(),
        ..RecvStats::default()
    };
    received_sounds(&stats, |sink| {
        let (_, of_share, _) = sinks.iter().find(|(id, ..)| SinkId(*id) == sink)?;
        Some((MIA.into(), *of_share))
    })
}

fn sent(ms_since_open: u64, frames_sent: u64) -> Box<Stats> {
    Box::new(Stats {
        codec: "AV1",
        ms_since_open,
        frames_sent,
        key_frames_sent: 3,
        bandwidth_estimate_bps: Some(20_000_000),
        frames_skipped_backlog: 1,
        frames_skipped_rate: 2,
        encoded_width: Some(2560),
        encoded_height: Some(1440),
        encoder_output_bps: Some(6_500_000),
        encode_ms_median: Some(2.5),
        frame_interval_ms_p95: Some(17.9),
        rtt_ms: Some(12.0),
        loss_fraction: Some(0.5),
        nacks: 9,
        plis: 1,
        encoder: Some("VAAPI"),
        hardware: Some(true),
        audio: Some(AudioStats {
            bitrate_bps: 126_720,
            encode_ms_median: Some(0.35),
            ..AudioStats::default()
        }),
        ..Stats::default()
    })
}

fn figures(stats: &DebugStats, of: StreamOf) -> &StreamStats {
    let mut found = stats.streams.iter().filter(|stream| stream.of == of);
    let stream = found.next().unwrap_or_else(|| panic!("no {of:?}"));
    assert!(found.next().is_none(), "{of:?} twice");
    stream
}

/// Everything a call can send and receive, reported twice a second apart.
fn everything() -> Gathering {
    let mut all = Gathering::new();
    all.news(DebugNews::Server(
        "wss://voice.example:3100/voice?v=4".into(),
    ));
    all.news(DebugNews::Mic(Box::new(MicStats {
        bitrate_bps: 64_000,
        loss_fraction: Some(0.25),
        packets_lost: Some(2),
        jitter_ms: Some(1.25),
        rtt_ms: Some(20.0),
        encode_ms_median: Some(0.2),
        ..MicStats::default()
    })));
    for (ms, frames) in [(2000, 100), (3000, 160)] {
        all.news(DebugNews::Sending(VideoSource::Screen, sent(ms, frames)));
    }
    let mut camera = sent(1000, 30);
    camera.audio = None;
    all.news(DebugNews::Sending(VideoSource::Camera, camera));
    all.news(sounds(1000, &[(3, false, 1000), (4, true, 5000)]));
    all.news(sounds(3000, &[(3, false, 5000), (4, true, 9000)]));
    for (sink, hold_ms) in [(3, 0.0), (4, 30.0)] {
        let stats = PlayoutStats {
            lost: 11,
            concealed_ms: 60.0,
            current_delay_ms: 45.0,
            jitter_ms: 3.0,
            hold_ms,
            ..PlayoutStats::default()
        };
        all.news(DebugNews::Played(SinkId(sink), Box::new(stats)));
    }
    let mut watched = row(9);
    watched.frames_dropped.incomplete = 1;
    watched.frames_dropped.behind = 2;
    watched.frames_dropped.decode = 3;
    watched.frames_dropped.late = 4;
    watched.frames_dropped.no_surface = 5;
    all.watched(vec![(tile(MIA, VideoSource::Screen), watched)]);
    all
}

#[tokio::test]
async fn every_figure_there_is_has_a_source_in_some_stream() {
    let stats = everything().stats(&ME.into(), Some(24.0));
    assert_eq!(stats.server, "wss://voice.example:3100");
    assert_eq!(stats.rtt_ms, Some(24.0));
    let kinds: Vec<&StreamOf> = stats.streams.iter().map(|stream| &stream.of).collect();
    assert_eq!(
        kinds,
        [
            &StreamOf::OurMic,
            &StreamOf::OurShare,
            &StreamOf::OurShareSound,
            &StreamOf::OurCamera,
            &StreamOf::Voice(MIA.into()),
            &StreamOf::ShareSound(MIA.into()),
            &StreamOf::Video(tile(MIA, VideoSource::Screen)),
        ]
    );
    let known: std::collections::BTreeSet<Figure> = stats
        .streams
        .iter()
        .flat_map(|stream| stream.figures.keys().copied())
        .collect();
    assert_eq!(known.len(), 27);
}

#[tokio::test]
async fn what_we_send_is_read_from_its_engines_reports() {
    use Figure::*;
    let stats = everything().stats(&ME.into(), None);
    let share = figures(&stats, StreamOf::OurShare);
    assert_eq!((share.codec.as_str(), share.hardware), ("AV1", Some(true)));
    assert_eq!(share.coder.as_deref(), Some("VAAPI"));
    let expected = [
        (Kbps, 6500.0),
        (AvailableKbps, 20_000.0),
        (Fps, 60.0),
        (Width, 2560.0),
        (Height, 1440.0),
        (EncodeMs, 2.5),
        (Rtt, 12.0),
        (LossShare, 0.5),
        (Nacks, 9.0),
        (Plis, 1.0),
        (KeyFrames, 3.0),
        (FramesSkipped, 3.0),
        (GapP95Ms, 17.9),
    ];
    assert_eq!(share.figures, expected.into());
    // One report says nothing of a rate.
    let camera = figures(&stats, StreamOf::OurCamera);
    assert!(!camera.figures.contains_key(&Fps));
    let sound = figures(&stats, StreamOf::OurShareSound);
    assert_eq!(sound.figures, [(Kbps, 126.72), (EncodeMs, 0.35)].into());
    let mic = figures(&stats, StreamOf::OurMic);
    let expected = [
        (Kbps, 64.0),
        (EncodeMs, 0.2),
        (Rtt, 20.0),
        (LossShare, 0.25),
        (Lost, 2.0),
        (JitterMs, 1.25),
    ];
    assert_eq!(mic.figures, expected.into());
}

#[tokio::test]
async fn a_sound_received_joins_what_came_with_what_was_played() {
    use Figure::*;
    let mut all = everything();
    let stats = all.stats(&ME.into(), None);
    let sound = figures(&stats, StreamOf::ShareSound(MIA.into()));
    // 4000 bytes in two seconds.
    let expected = [
        (Kbps, 16.0),
        (LossShare, 0.5),
        (Lost, 11.0),
        (Nacks, 4.0),
        (JitterMs, 3.0),
        (BufferMs, 45.0),
        (ConcealedMs, 60.0),
        (SyncHoldMs, 30.0),
    ];
    assert_eq!(sound.figures, expected.into());
    // A voice is held to nothing.
    let voice = figures(&stats, StreamOf::Voice(MIA.into()));
    assert!(!voice.figures.contains_key(&SyncHoldMs));

    // A sink that left takes its playout with it, and one that started again has no rate yet.
    all.news(sounds(4000, &[(3, false, 10)]));
    let stats = all.stats(&ME.into(), None);
    assert!(
        !figures(&stats, StreamOf::Voice(MIA.into()))
            .figures
            .contains_key(&Kbps)
    );
    assert_eq!(all.played.keys().collect::<Vec<_>>(), [&SinkId(3)]);
}

#[tokio::test]
async fn a_picture_received_has_its_drops_by_cause_and_the_hold_of_its_sound() {
    use Figure::*;
    let mut all = everything();
    let shared = tile(MIA, VideoSource::Screen);
    let stats = all.stats(&ME.into(), None);
    let video = figures(&stats, StreamOf::Video(shared.clone()));
    assert_eq!((video.codec.as_str(), video.hardware), ("H264", Some(true)));
    let expected = [
        (Kbps, 6000.0),
        (Fps, 59.0),
        (Width, 1920.0),
        (Height, 1080.0),
        (DecodeMs, 2.5),
        (LossShare, 0.25),
        (Lost, 5.0),
        (Nacks, 6.0),
        (Plis, 7.0),
        (KeyFrames, 8.0),
        (Decoded, 590.0),
        (Presented, 580.0),
        (DroppedIncomplete, 1.0),
        (DroppedBehind, 2.0),
        (DroppedDecode, 3.0),
        (DroppedLate, 4.0),
        (DroppedNoSurface, 5.0),
        (SyncOffsetMs, -3.0),
        (SyncHoldMs, 30.0),
        (JitterMs, 1.5),
        (BufferMs, 40.0),
    ];
    assert_eq!(video.figures, expected.into());

    // A camera has no sound of its own; our own preview is not received.
    let mia_camera = tile(MIA, VideoSource::Camera);
    all.watched(vec![
        (mia_camera.clone(), row(10)),
        (tile(ME, VideoSource::Screen), row(11)),
    ]);
    let stats = all.stats(&ME.into(), None);
    let videos = stats.streams.iter().filter_map(|stream| match &stream.of {
        StreamOf::Video(tile) => Some((tile, stream.figures.contains_key(&SyncHoldMs))),
        _ => None,
    });
    assert_eq!(videos.collect::<Vec<_>>(), [(&mia_camera, false)]);
    all.video_gone(SinkId(10));
    assert!(all.videos.iter().all(|(tile, _)| tile != &mia_camera));
}

#[tokio::test]
async fn what_is_over_is_not_told_of_again() {
    let of = |all: &Gathering| all.stats(&ME.into(), None).streams.len();
    let mut all = everything();
    assert_eq!(of(&all), 7);
    all.sending_ended(VideoSource::Screen);
    assert_eq!(of(&all), 5);
    all.sending_ended(VideoSource::Camera);
    assert_eq!(of(&all), 4);
    all.clear();
    assert_eq!(of(&all), 0);
    assert!(!all.server.is_empty());
    all.call_ended();
    assert!(all.server.is_empty());
}

#[test]
fn the_server_is_named_without_what_is_asked_of_it() {
    assert_eq!(
        origin("wss://v.example:3100/voice?v=4"),
        "wss://v.example:3100"
    );
    assert_eq!(origin("ws://127.0.0.1:9"), "ws://127.0.0.1:9");
    assert_eq!(origin("odd"), "odd");
}
