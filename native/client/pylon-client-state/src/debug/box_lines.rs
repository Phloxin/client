//! The lines of the box on a tile: what codes the stream, its size and rate, then how it fares.

use pylon_call_api::{Figure, ShareState, StreamStats, VideoSource, WatchState};

use crate::{ClientModel, StageTile};

/// Past this share of lost packets a line warns.
const LOSS_LIMIT: f64 = 0.02;

/// Why pictures are dropped, in the order they are listed.
pub const DROPS: [(Figure, &str); 5] = [
    (Figure::DroppedIncomplete, "incomplete"),
    (Figure::DroppedBehind, "behind"),
    (Figure::DroppedDecode, "decode"),
    (Figure::DroppedLate, "late"),
    (Figure::DroppedNoSurface, "no surface"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub label: &'static str,
    pub value: String,
    /// Worth a look.
    pub warns: bool,
    /// On the codec's line: whether the graphics card codes it. `None`: not known.
    pub hardware: Option<bool>,
}

/// The stream a box is about, as it is known without any figure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Subject {
    pub ours: bool,
    pub codec: Option<String>,
    pub hardware: Option<bool>,
    /// Why it cannot be shown.
    pub failed: Option<String>,
}

impl Subject {
    pub(super) fn new(model: &ClientModel, tile: &StageTile) -> Self {
        let sent = match tile.key.source {
            VideoSource::Screen => &model.core.share,
            VideoSource::Camera => &model.core.camera,
        };
        let hardware = match sent {
            ShareState::Live { hardware, .. } if tile.is_self => Some(*hardware),
            _ => None,
        };
        let mut received = model.core.video.iter().filter(|_| !tile.is_self);
        let failed = received
            .find(|video| video.tile == tile.key)
            .and_then(|video| match &video.watch {
                WatchState::Failed(why) => Some(why.clone()),
                _ => None,
            });
        Self {
            ours: tile.is_self,
            codec: tile.codec.clone(),
            hardware,
            failed,
        }
    }
}

/// "850 kbps", "4.21 Mbps", "12.3 Mbps".
pub fn bitrate(kbps: f64) -> String {
    if kbps >= 10_000.0 {
        format!("{:.1} Mbps", kbps / 1000.0)
    } else if kbps >= 1000.0 {
        format!("{:.2} Mbps", kbps / 1000.0)
    } else {
        format!("{} kbps", kbps.round())
    }
}

/// "0%", "0.4%", "12%".
fn percent(share: f64) -> String {
    let percent = share * 100.0;
    if percent > 0.0 && percent < 10.0 {
        format!("{percent:.1}%")
    } else {
        format!("{}%", percent.round())
    }
}

/// "+3 ms", "-12 ms".
fn signed_ms(ms: f64) -> String {
    match ms.round() {
        rounded if rounded > 0.0 => format!("+{rounded} ms"),
        rounded if rounded < 0.0 => format!("{rounded} ms"),
        _ => "0 ms".to_owned(),
    }
}

/// The causes with a dropped picture, and how many.
pub fn drop_causes(stats: &StreamStats) -> Vec<(&'static str, f64)> {
    let count = |(figure, label): (Figure, &'static str)| {
        let count = stats.figures.get(&figure).copied()?;
        (count > 0.0).then_some((label, count))
    };
    DROPS.into_iter().filter_map(count).collect()
}

/// All dropped pictures. `None` when nobody counts them.
pub fn dropped(stats: &StreamStats) -> Option<f64> {
    let counts = DROPS
        .iter()
        .filter_map(|(figure, _)| stats.figures.get(figure));
    counts.copied().reduce(|sum, count| sum + count)
}

/// The box's lines, those without a value left out. Without figures there is the codec, and that
/// they are on their way.
pub fn lines(subject: &Subject, stats: Option<&StreamStats>) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut push = |label, value: Option<String>, warns| {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            lines.push(Line {
                label,
                value,
                warns,
                hardware: None,
            });
        }
    };
    let told = stats.map(|stats| stats.codec.clone());
    let codec = told
        .filter(|codec| !codec.is_empty())
        .or_else(|| subject.codec.clone());
    let codec = codec.map_or_else(|| "—".to_owned(), |codec| codec.to_uppercase());
    push("Codec", Some(codec), false);

    if let Some(stats) = stats {
        use Figure::*;
        let figure = |figure| stats.figures.get(&figure).copied();
        let count = |of| figure(of).map(|count| count.to_string());
        let ms = |of| figure(of).map(|ms| format!("{} ms", ms.round()));
        let some = |of| figure(of).is_some_and(|count| count > 0.0);
        push("Failed", subject.failed.clone(), true);
        let coder = if subject.ours { "Encoder" } else { "Decoder" };
        push(coder, stats.coder.clone(), false);
        let size = figure(Width).zip(figure(Height));
        push("Resolution", size.map(|(w, h)| format!("{w}×{h}")), false);
        push("FPS", figure(Fps).map(|fps| fps.round().to_string()), false);
        push("Bitrate", figure(Kbps).map(bitrate), false);
        if subject.ours {
            let encode = figure(EncodeMs).map(|ms| format!("{ms:.1} ms/frame"));
            push("Encode", encode, false);
            push("Available", figure(AvailableKbps).map(bitrate), false);
            push("RTT", ms(Rtt), false);
            let loss = figure(LossShare);
            push("Loss", loss.map(percent), loss > Some(LOSS_LIMIT));
            let gap = figure(GapP95Ms).map(|ms| format!("{ms:.1} ms"));
            push("Frame gap p95", gap, false);
            push("Skipped", count(FramesSkipped), some(FramesSkipped));
        } else {
            push("Jitter buffer", ms(BufferMs), false);
            let causes: Vec<String> = drop_causes(stats)
                .iter()
                .map(|(label, count)| format!("{label} {count}"))
                .collect();
            let dropped = dropped(stats).map(|count| match causes.is_empty() {
                true => count.to_string(),
                false => format!("{count} ({})", causes.join(", ")),
            });
            push("Dropped", dropped, !causes.is_empty());
            push("Packets lost", count(Lost), some(Lost));
            push("Sync offset", figure(SyncOffsetMs).map(signed_ms), false);
            push("Sync hold", ms(SyncHoldMs), false);
        }
    } else {
        push("Stats", Some("collecting…".to_owned()), false);
    }
    lines[0].hardware = stats.and_then(|stats| stats.hardware).or(subject.hardware);
    lines
}
