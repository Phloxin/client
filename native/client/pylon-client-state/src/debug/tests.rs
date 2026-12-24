use pylon_call_api::{ClientId, Figure, StreamOf, StreamStats, TileKey, VideoSource};

use super::box_lines::{Line, Subject, bitrate, drop_causes, lines};
use super::card::{Card, Chart, card, warnings};
use super::history::{History, MISSED, SAMPLES, grown, take};
use crate::ClientModel;

fn mia() -> ClientId {
    2.into()
}

fn mias_screen() -> StreamOf {
    StreamOf::Video(TileKey {
        client: mia(),
        source: VideoSource::Screen,
    })
}

fn stats(of: StreamOf, codec: &str, figures: &[(Figure, f64)]) -> StreamStats {
    StreamStats {
        of,
        codec: codec.into(),
        coder: None,
        hardware: None,
        figures: figures.iter().copied().collect(),
    }
}

fn ours() -> Subject {
    Subject {
        ours: true,
        ..Subject::default()
    }
}

fn line<'a>(lines: &'a [Line], label: &str) -> Option<&'a Line> {
    lines.iter().find(|line| line.label == label)
}

fn value<'a>(lines: &'a [Line], label: &str) -> &'a str {
    let line = line(lines, label).unwrap_or_else(|| panic!("no line {label}"));
    &line.value
}

fn labels(lines: &[Line]) -> Vec<&'static str> {
    lines.iter().map(|line| line.label).collect()
}

/// The streams after these figures of one stream, a second apart.
fn over_time(seconds: &[StreamStats]) -> Vec<History> {
    let mut streams = Vec::new();
    for (second, stats) in seconds.iter().enumerate() {
        take(
            &mut streams,
            std::slice::from_ref(stats),
            second as u64 * 1000,
        );
    }
    streams
}

fn card_of(seconds: &[StreamStats]) -> Card {
    card(&ClientModel::new(), &over_time(seconds)[0])
}

fn chart<'a>(card: &'a Card, title: &str) -> &'a Chart {
    let mut charts = card.charts.iter();
    charts.find(|chart| chart.title == title).unwrap()
}

// ── The box on a tile ──────────────────────────────────────────────────────

#[test]
fn a_bitrate_is_in_megabits_from_a_thousand_kilobits() {
    assert_eq!(bitrate(850.4), "850 kbps");
    assert_eq!(bitrate(4210.0), "4.21 Mbps");
    assert_eq!(bitrate(12345.0), "12.3 Mbps");
}

#[test]
fn before_the_first_figures_there_is_the_codec_and_that_they_are_collected() {
    let subject = Subject {
        codec: Some("AV1".into()),
        hardware: Some(false),
        ..ours()
    };
    let lines = lines(&subject, None);
    assert_eq!(labels(&lines), ["Codec", "Stats"]);
    assert_eq!(lines[0].value, "AV1");
    assert_eq!(lines[0].hardware, Some(false));
    assert_eq!(lines[1].value, "collecting…");
}

#[test]
fn a_received_stream_shows_its_decoder_size_rate_and_health() {
    use Figure::*;
    let mut stats = stats(
        mias_screen(),
        "VP9",
        &[
            (Width, 1920.0),
            (Height, 1080.0),
            (Fps, 59.7),
            (Kbps, 4210.0),
            (BufferMs, 18.4),
            (DroppedLate, 3.0),
            (DroppedBehind, 0.0),
            (Lost, 0.0),
            (SyncOffsetMs, 3.4),
            (SyncHoldMs, 30.2),
        ],
    );
    stats.coder = Some("VAAPI".into());
    stats.hardware = Some(true);
    let lines = lines(&Subject::default(), Some(&stats));
    assert_eq!(
        labels(&lines),
        [
            "Codec",
            "Decoder",
            "Resolution",
            "FPS",
            "Bitrate",
            "Jitter buffer",
            "Dropped",
            "Packets lost",
            "Sync offset",
            "Sync hold",
        ]
    );
    assert_eq!(value(&lines, "Codec"), "VP9");
    assert_eq!(lines[0].hardware, Some(true));
    assert_eq!(value(&lines, "Decoder"), "VAAPI");
    assert_eq!(value(&lines, "Resolution"), "1920×1080");
    assert_eq!(value(&lines, "FPS"), "60");
    assert_eq!(value(&lines, "Bitrate"), "4.21 Mbps");
    assert_eq!(value(&lines, "Jitter buffer"), "18 ms");
    assert_eq!(value(&lines, "Dropped"), "3 (late 3)");
    assert_eq!(value(&lines, "Packets lost"), "0");
    assert_eq!(value(&lines, "Sync offset"), "+3 ms");
    assert_eq!(value(&lines, "Sync hold"), "30 ms");
    let warned: Vec<_> = lines.iter().filter(|line| line.warns).collect();
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0].label, "Dropped");
}

#[test]
fn our_own_share_shows_its_encoder_and_how_the_sending_fares() {
    use Figure::*;
    let mut stats = stats(
        StreamOf::OurShare,
        "AV1",
        &[
            (Width, 2560.0),
            (Height, 1440.0),
            (Fps, 60.0),
            (Kbps, 8000.0),
            (EncodeMs, 3.26),
            (AvailableKbps, 12_000.0),
            (Rtt, 21.6),
            (LossShare, 0.004),
            (GapP95Ms, 17.9),
            (FramesSkipped, 3.0),
        ],
    );
    stats.coder = Some("NVENC".into());
    stats.hardware = Some(true);
    let lines = lines(&ours(), Some(&stats));
    assert_eq!(
        labels(&lines),
        [
            "Codec",
            "Encoder",
            "Resolution",
            "FPS",
            "Bitrate",
            "Encode",
            "Available",
            "RTT",
            "Loss",
            "Frame gap p95",
            "Skipped",
        ]
    );
    assert_eq!(lines[0].hardware, Some(true));
    assert_eq!(value(&lines, "Encoder"), "NVENC");
    assert_eq!(value(&lines, "Bitrate"), "8.00 Mbps");
    assert_eq!(value(&lines, "Encode"), "3.3 ms/frame");
    assert_eq!(value(&lines, "Available"), "12.0 Mbps");
    assert_eq!(value(&lines, "RTT"), "22 ms");
    assert_eq!(value(&lines, "Loss"), "0.4%");
    assert_eq!(value(&lines, "Frame gap p95"), "17.9 ms");
    assert!(line(&lines, "Skipped").unwrap().warns);
    assert!(!line(&lines, "Loss").unwrap().warns);
}

#[test]
fn a_share_that_loses_more_than_two_percent_warns() {
    let lossy = |share| {
        let stats = stats(StreamOf::OurShare, "AV1", &[(Figure::LossShare, share)]);
        let lines = lines(&ours(), Some(&stats));
        let loss = line(&lines, "Loss").unwrap();
        (loss.value.clone(), loss.warns)
    };
    assert_eq!(lossy(0.0), ("0%".into(), false));
    assert_eq!(lossy(0.02), ("2.0%".into(), false));
    assert_eq!(lossy(0.12), ("12%".into(), true));
}

#[test]
fn lines_without_a_value_are_left_out_and_an_unknown_coder_has_no_mark() {
    let stats = stats(StreamOf::OurShare, "H264 High", &[]);
    let lines = lines(&ours(), Some(&stats));
    assert_eq!(labels(&lines), ["Codec"]);
    assert_eq!(lines[0].value, "H264 HIGH");
    assert_eq!(lines[0].hardware, None);
}

#[test]
fn only_the_causes_that_dropped_pictures_are_named_in_a_fixed_order() {
    use Figure::*;
    let with = |figures: &[(Figure, f64)]| drop_causes(&stats(mias_screen(), "AV1", figures));
    assert_eq!(
        with(&[
            (DroppedNoSurface, 1.0),
            (DroppedLate, 4.0),
            (DroppedDecode, 0.0),
            (DroppedBehind, 2.0),
            (DroppedIncomplete, 0.0),
        ]),
        [("behind", 2.0), ("late", 4.0), ("no surface", 1.0)]
    );
    assert_eq!(with(&[(DroppedLate, 0.0)]), []);
    assert_eq!(with(&[]), []);
}

#[test]
fn a_received_stream_that_failed_says_why() {
    let subject = Subject {
        failed: Some("its pictures could not be imported".into()),
        ..Subject::default()
    };
    let lines = lines(&subject, Some(&stats(mias_screen(), "AV1", &[])));
    let failed = line(&lines, "Failed").unwrap();
    assert_eq!(failed.value, "its pictures could not be imported");
    assert!(failed.warns);
}

#[test]
fn how_a_picture_is_off_its_sound_has_a_sign() {
    let offset = |ms| {
        let stats = stats(mias_screen(), "AV1", &[(Figure::SyncOffsetMs, ms)]);
        value(&lines(&Subject::default(), Some(&stats)), "Sync offset").to_owned()
    };
    assert_eq!(offset(-12.4), "-12 ms");
    assert_eq!(offset(-0.3), "0 ms");
    assert_eq!(offset(7.0), "+7 ms");
}

// ── What is kept ───────────────────────────────────────────────────────────

#[test]
fn a_counter_that_went_backwards_or_is_missing_gives_no_growth() {
    assert_eq!(grown(Some(20.0), Some(25.0)), Some(5.0));
    assert_eq!(grown(Some(20.0), Some(20.0)), Some(0.0));
    assert_eq!(grown(Some(20.0), Some(0.0)), None);
    assert_eq!(grown(None, Some(5.0)), None);
    assert_eq!(grown(Some(5.0), None), None);
}

#[test]
fn made_up_sound_is_counted_by_the_second_in_samples() {
    let voice = |ms| stats(StreamOf::Voice(mia()), "Opus", &[(Figure::ConcealedMs, ms)]);
    let streams = over_time(&[voice(100.0), voice(160.0), voice(160.0), voice(10.0)]);
    let concealed = streams[0].samples.iter().map(|sample| sample.concealed);
    assert_eq!(
        concealed.collect::<Vec<_>>(),
        [None, Some(2880.0), Some(0.0), None]
    );
}

#[test]
fn two_minutes_are_kept_and_a_stream_goes_after_ten_seconds_without_news() {
    let voice = stats(StreamOf::Voice(mia()), "Opus", &[(Figure::Kbps, 64.0)]);
    let mut streams = over_time(&vec![voice.clone(); SAMPLES + 5]);
    assert_eq!(streams[0].samples.len(), SAMPLES);
    assert_eq!(streams[0].samples[0].at_ms, 5000);
    for _ in 1..MISSED {
        take(&mut streams, &[], 0);
    }
    assert_eq!(streams.len(), 1, "a missed report wipes nothing");
    take(&mut streams, &[voice], 0);
    for _ in 1..MISSED {
        take(&mut streams, &[], 0);
    }
    assert_eq!(streams.len(), 1, "it counts anew after each report");
    take(&mut streams, &[], 0);
    assert!(streams.is_empty());
}

// ── The cards ──────────────────────────────────────────────────────────────

#[test]
fn a_stream_warns_of_what_is_past_its_limit_and_not_of_what_is_at_it() {
    use Figure::*;
    let of = |of: &StreamOf, figures: &[(Figure, f64)]| {
        warnings(&over_time(&[stats(of.clone(), "", figures)])[0])
    };
    let share = StreamOf::OurShare;
    let high = [
        (Rtt, 210.4),
        (LossShare, 0.031),
        (EncodeMs, 40.0),
        (JitterMs, 99.0),
    ];
    assert_eq!(of(&share, &high), ["rtt 210ms", "loss 3.1%", "enc 40ms"]);
    assert_eq!(
        of(&StreamOf::OurMic, &high),
        ["rtt 210ms", "loss 3.1%", "jitter 99ms"]
    );
    let at = [(Rtt, 150.0), (LossShare, 0.02), (EncodeMs, 33.0)];
    assert!(of(&share, &at).is_empty());

    let late = [(BufferMs, 300.0), (JitterMs, 31.0)];
    assert_eq!(of(&mias_screen(), &late), ["jitbuf 300ms", "jitter 31ms"]);
    // A voice is held longer before that is trouble.
    let voice = StreamOf::Voice(mia());
    assert_eq!(of(&voice, &late), ["jitter 31ms"]);
    assert_eq!(of(&voice, &[(BufferMs, 1001.0)]), ["jitbuf 1001ms"]);
}

#[test]
fn a_second_with_much_made_up_sound_warns() {
    let voice = |ms| stats(StreamOf::Voice(mia()), "Opus", &[(Figure::ConcealedMs, ms)]);
    assert!(warnings(&over_time(&[voice(0.0), voice(50.0)])[0]).is_empty());
    let streams = over_time(&[voice(0.0), voice(60.0)]);
    assert_eq!(warnings(&streams[0]), ["plc 2880"]);
}

#[test]
fn a_chart_has_a_point_for_every_second_and_breaks_where_one_is_missing() {
    let share = |rtt: Option<f64>| {
        let figures: Vec<_> = rtt.map(|rtt| (Figure::Rtt, rtt)).into_iter().collect();
        stats(StreamOf::OurShare, "AV1", &figures)
    };
    let card = card_of(&[
        share(Some(20.5)),
        share(None),
        share(Some(160.0)),
        share(None),
    ]);
    let rtt = chart(&card, "RTT");
    assert_eq!(rtt.times, [0, 1000, 2000, 3000]);
    assert_eq!(rtt.limit, Some(150.0));
    assert_eq!(rtt.curves[0].points, [Some(20.5), None, Some(160.0), None]);
    // The newest known value stands beside the title.
    assert_eq!(rtt.curves[0].latest, "160");
    assert!(rtt.curves[0].over);
    // Nothing was ever measured for the others.
    assert_eq!(card.charts.len(), 1);
}

#[test]
fn each_kind_of_stream_has_its_charts_and_counters() {
    use Figure::*;
    let all = [
        Kbps,
        AvailableKbps,
        Fps,
        EncodeMs,
        Rtt,
        LossShare,
        JitterMs,
        BufferMs,
        ConcealedMs,
        SyncOffsetMs,
        SyncHoldMs,
    ];
    let all = all.map(|figure| (figure, 1.0));
    let of = |of: StreamOf| {
        let stats = stats(of, "Opus", &all);
        let card = card_of(&[stats.clone(), stats]);
        let charts: Vec<&str> = card.charts.iter().map(|chart| chart.title).collect();
        let counters: Vec<&str> = card
            .counters
            .iter()
            .map(|(label, _)| label.as_str())
            .collect();
        (charts.join(", "), counters.join(", "))
    };
    let expect = |charts: &str, counters: &str| (charts.to_owned(), counters.to_owned());
    let sent = "Bitrate, FPS / encode, RTT, Loss";
    assert_eq!(of(StreamOf::OurShare), expect(sent, "nack, pli, impl"));
    assert_eq!(of(StreamOf::OurCamera), expect(sent, "nack, pli, impl"));
    assert_eq!(
        of(StreamOf::OurMic),
        expect("Bitrate, Encode, RTT / jitter", "lost, loss%, encode ms")
    );
    assert_eq!(
        of(mias_screen()),
        expect(
            "Bitrate, FPS, Jitter buffer, Sync with sound",
            "decoded, presented, dropped, dropped incomplete, dropped behind, dropped decode, \
             dropped late, dropped no surface, keyframes, pli, nack, lost, decoder"
        )
    );
    let sound = "Bitrate, Delay, Concealed";
    assert_eq!(of(StreamOf::Voice(mia())), expect(sound, "lost, jitter"));
    assert_eq!(
        of(StreamOf::ShareSound(mia())),
        expect(sound, "lost, jitter, hold")
    );
}

#[test]
fn a_counter_without_a_value_is_a_dash_and_not_a_zero() {
    let card = card_of(&[stats(mias_screen(), "AV1", &[(Figure::Lost, 0.0)])]);
    let value = |label: &str| {
        let mut counters = card.counters.iter();
        &counters.find(|(l, _)| l == label).unwrap().1
    };
    assert_eq!(value("lost"), "0");
    assert_eq!(value("nack"), "—");
    assert_eq!(value("dropped"), "—");
    assert_eq!(value("decoder"), "—");
}
