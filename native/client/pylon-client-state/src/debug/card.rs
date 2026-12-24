//! A stream's card in the Connection Info tab: what it is, what is past its limit, its charts of the
//! last two minutes and its counters.

use pylon_call_api::{Figure, StreamOf, VideoSource, ViewRole};

use super::box_lines::{DROPS, dropped};
use super::history::{History, Sample};
use crate::ClientModel;

/// Rules of thumb for spotting trouble, not limits of any protocol: each is a dashed line in its
/// chart, and a red badge while the latest sample is past it.
mod limit {
    pub const RTT_MS: f64 = 150.0;
    pub const JITTER_MS: f64 = 30.0;
    /// Pictures break and sound drops out above this.
    pub const LOSS: f64 = 0.02;
    /// One picture's time at 30 a second: the encoder cannot keep up.
    pub const ENCODE_MS: f64 = 33.0;
    pub const PICTURE_BUFFER_MS: f64 = 250.0;
    pub const SOUND_BUFFER_MS: f64 = 1000.0;
    /// 50 ms of made-up sound in a second, which is heard.
    pub const CONCEALED: f64 = 2400.0;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Codec,
    Good,
    Warn,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    pub text: String,
    pub tone: Tone,
}

impl Badge {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub of: StreamOf,
    pub title: String,
    /// Which of a person's streams it is.
    pub kind: Option<&'static str>,
    pub badges: Vec<Badge>,
    /// What is past its limit now, each a red badge.
    pub warnings: Vec<String>,
    pub charts: Vec<Chart>,
    pub counters: Vec<(String, String)>,
}

/// What a line of a chart is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    Accent,
    Blue,
    Green,
    Amber,
    Red,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chart {
    pub title: &'static str,
    pub unit: &'static str,
    /// When each point was measured, in milliseconds of Unix time.
    pub times: Vec<u64>,
    pub curves: Vec<Curve>,
    /// Belongs to the first curve.
    pub limit: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Curve {
    pub colour: Colour,
    /// As many as there are times; the line breaks where one is missing.
    pub points: Vec<Option<f64>>,
    /// The newest known value.
    pub latest: String,
    pub over: bool,
}

type Read = fn(&Sample) -> Option<f64>;

/// A chart's title, its unit, the limit of its first curve, and its curves.
type Drawn = (
    &'static str,
    &'static str,
    Option<f64>,
    &'static [(Colour, Read)],
);

/// Reads one figure of a sample.
macro_rules! read {
    ($figure:ident) => {
        |sample: &Sample| sample.stats.figures.get(&Figure::$figure).copied()
    };
}

const PICTURE_SENT: &[Drawn] = &[
    (
        "Bitrate",
        "kbps",
        None,
        &[
            (Colour::Accent, read!(Kbps)),
            (Colour::Blue, read!(AvailableKbps)),
        ],
    ),
    (
        "FPS / encode",
        "",
        None,
        &[
            (Colour::Green, read!(Fps)),
            (Colour::Amber, read!(EncodeMs)),
        ],
    ),
    (
        "RTT",
        "ms",
        Some(limit::RTT_MS),
        &[(Colour::Amber, read!(Rtt))],
    ),
    (
        "Loss",
        "%",
        Some(limit::LOSS * 100.0),
        &[(Colour::Red, |sample| {
            let share = sample.stats.figures.get(&Figure::LossShare)?;
            Some(share * 100.0)
        })],
    ),
];

const SOUND_SENT: &[Drawn] = &[
    ("Bitrate", "kbps", None, &[(Colour::Accent, read!(Kbps))]),
    ("Encode", "ms", None, &[(Colour::Blue, read!(EncodeMs))]),
    (
        "RTT / jitter",
        "ms",
        Some(limit::RTT_MS),
        &[(Colour::Amber, read!(Rtt)), (Colour::Blue, read!(JitterMs))],
    ),
];

const PICTURE_RECEIVED: &[Drawn] = &[
    ("Bitrate", "kbps", None, &[(Colour::Accent, read!(Kbps))]),
    ("FPS", "", None, &[(Colour::Green, read!(Fps))]),
    (
        "Jitter buffer",
        "ms",
        Some(limit::PICTURE_BUFFER_MS),
        &[
            (Colour::Blue, read!(BufferMs)),
            (Colour::Amber, read!(JitterMs)),
        ],
    ),
    // How much later a picture is handed out than the sound of the same instant plays, and how much
    // of the sound's delay holds it to the picture.
    (
        "Sync with sound",
        "ms",
        None,
        &[
            (Colour::Green, read!(SyncOffsetMs)),
            (Colour::Blue, read!(SyncHoldMs)),
        ],
    ),
];

const SOUND_RECEIVED: &[Drawn] = &[
    ("Bitrate", "kbps", None, &[(Colour::Accent, read!(Kbps))]),
    (
        "Delay",
        "ms",
        Some(limit::SOUND_BUFFER_MS),
        &[(Colour::Blue, read!(BufferMs))],
    ),
    (
        "Concealed",
        "",
        Some(limit::CONCEALED),
        &[(Colour::Amber, |sample| sample.concealed)],
    ),
];

/// Which way a stream goes and what it carries.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Kind {
    ours: bool,
    picture: bool,
    label: &'static str,
}

fn kind(of: &StreamOf) -> Kind {
    let (ours, picture, label) = match of {
        StreamOf::OurMic => (true, false, "Microphone"),
        StreamOf::OurShare => (true, true, "Screen"),
        StreamOf::OurShareSound => (true, false, "Screen Audio"),
        StreamOf::OurCamera => (true, true, "Camera"),
        StreamOf::Voice(_) => (false, false, "Microphone"),
        StreamOf::Video(tile) => match tile.source {
            VideoSource::Screen => (false, true, "Screen"),
            VideoSource::Camera => (false, true, "Camera"),
        },
        StreamOf::ShareSound(_) => (false, false, "Screen Audio"),
    };
    Kind {
        ours,
        picture,
        label,
    }
}

/// What is past its limit in the latest sample: "rtt 210ms".
pub fn warnings(stream: &History) -> Vec<String> {
    let mut out = Vec::new();
    let over = |figure, limit| stream.figure(figure).filter(|value| *value > limit);
    let ms = |name: &str, ms: f64| format!("{name} {}ms", ms.round());
    let kind = kind(&stream.of);
    if kind.ours {
        out.extend(over(Figure::Rtt, limit::RTT_MS).map(|v| ms("rtt", v)));
        out.extend(over(Figure::LossShare, limit::LOSS).map(|v| format!("loss {:.1}%", v * 100.0)));
        if kind.picture {
            out.extend(over(Figure::EncodeMs, limit::ENCODE_MS).map(|v| ms("enc", v)));
        } else {
            out.extend(over(Figure::JitterMs, limit::JITTER_MS).map(|v| ms("jitter", v)));
        }
        return out;
    }
    let buffer = if kind.picture {
        limit::PICTURE_BUFFER_MS
    } else {
        limit::SOUND_BUFFER_MS
    };
    out.extend(over(Figure::BufferMs, buffer).map(|v| ms("jitbuf", v)));
    out.extend(over(Figure::JitterMs, limit::JITTER_MS).map(|v| ms("jitter", v)));
    let concealed = stream.concealed().filter(|count| *count > limit::CONCEALED);
    out.extend(concealed.map(|count| format!("plc {count}")));
    out
}

/// A value beside a chart's title.
fn readout(value: Option<f64>) -> String {
    match value {
        None => "—".to_owned(),
        Some(v) if v.abs() >= 100.0 || v.fract() == 0.0 => v.round().to_string(),
        Some(v) => format!("{v:.1}"),
    }
}

/// The charts of a stream. A curve without a point is left out, and so is a chart without a curve.
fn charts(stream: &History, kind: Kind) -> Vec<Chart> {
    let charts = match (kind.ours, kind.picture) {
        (true, true) => PICTURE_SENT,
        (true, false) => SOUND_SENT,
        (false, true) => PICTURE_RECEIVED,
        (false, false) => SOUND_RECEIVED,
    };
    let samples = &stream.samples;
    let times: Vec<u64> = samples.iter().map(|sample| sample.at_ms).collect();
    let drawn = charts.iter().map(|&(title, unit, limit, curves)| {
        let curves = curves
            .iter()
            .enumerate()
            .filter_map(|(ix, &(colour, read))| {
                let points: Vec<Option<f64>> = samples.iter().map(read).collect();
                let latest = points.iter().rev().find_map(|point| *point)?;
                Some(Curve {
                    colour,
                    points,
                    latest: readout(Some(latest)),
                    over: ix == 0 && limit.is_some_and(|limit| latest > limit),
                })
            });
        Chart {
            title,
            unit,
            times: times.clone(),
            curves: curves.collect(),
            limit,
        }
    });
    drawn.filter(|chart| !chart.curves.is_empty()).collect()
}

fn counters(stream: &History, kind: Kind) -> Vec<(String, String)> {
    let whole = |value: Option<f64>| match value {
        Some(value) => value.round().to_string(),
        None => "—".to_owned(),
    };
    let count = |figure| whole(stream.figure(figure));
    let tenths = |value: Option<f64>| match value {
        Some(value) => format!("{value:.1}"),
        None => "—".to_owned(),
    };
    let coder = || {
        let coder = stream.newest.coder.clone();
        coder.unwrap_or_else(|| "—".to_owned())
    };
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |label: &str, value: String| out.push((label.to_owned(), value));
    match (kind.ours, kind.picture) {
        (true, true) => {
            push("nack", count(Figure::Nacks));
            push("pli", count(Figure::Plis));
            push("impl", coder());
        }
        (true, false) => {
            if stream.of == StreamOf::OurMic {
                push("lost", count(Figure::Lost));
                let loss = stream.figure(Figure::LossShare).map(|share| share * 100.0);
                push("loss%", tenths(loss));
            }
            let encode = stream.figure(Figure::EncodeMs);
            let encode = encode.map_or_else(|| "—".to_owned(), |ms| format!("{ms:.2}"));
            push("encode ms", encode);
        }
        (false, true) => {
            push("decoded", count(Figure::Decoded));
            push("presented", count(Figure::Presented));
            push("dropped", whole(dropped(&stream.newest)));
            for (figure, cause) in DROPS {
                push(&format!("dropped {cause}"), count(figure));
            }
            push("keyframes", count(Figure::KeyFrames));
            push("pli", count(Figure::Plis));
            push("nack", count(Figure::Nacks));
            push("lost", count(Figure::Lost));
            push("decoder", coder());
        }
        (false, false) => {
            push("lost", count(Figure::Lost));
            push("jitter", tenths(stream.figure(Figure::JitterMs)));
            if matches!(stream.of, StreamOf::ShareSound(_)) {
                push("hold", tenths(stream.figure(Figure::SyncHoldMs)));
            }
        }
    }
    out
}

pub(super) fn card(model: &ClientModel, stream: &History) -> Card {
    let kind = kind(&stream.of);
    let newest = &stream.newest;
    let mut badges = Vec::new();
    if !newest.codec.is_empty() {
        badges.push(Badge::new(newest.codec.to_uppercase(), Tone::Codec));
    }
    let size = stream
        .figure(Figure::Width)
        .zip(stream.figure(Figure::Height));
    if let Some((width, height)) = size.filter(|_| kind.ours) {
        let fps = stream.figure(Figure::Fps);
        let fps = fps.map_or_else(String::new, |fps| format!("@{}", fps.round()));
        badges.push(Badge::new(format!("{width}×{height}{fps}"), Tone::Plain));
    }
    if kind.picture {
        match newest.hardware {
            Some(true) => badges.push(Badge::new("HW", Tone::Good)),
            Some(false) => badges.push(Badge::new("SW", Tone::Warn)),
            None if kind.ours => badges.push(Badge::new("?", Tone::Plain)),
            None => {}
        }
    }
    if let StreamOf::Video(tile) = &stream.of {
        let video = model.core.video.iter().find(|video| &video.tile == tile);
        if let Some(pylon_call_api::WatchState::Failed(why)) = video.map(|video| &video.watch) {
            badges.push(Badge::new(format!("failed: {why}"), Tone::Danger));
        }
        if video.is_some_and(|video| video.paused) {
            badges.push(Badge::new("paused", Tone::Warn));
        }
        let role = model.last_view_roles.iter().find(|(of, _)| of == tile);
        if let Some((_, role)) = role {
            let role = match role {
                ViewRole::Focused => "focused",
                ViewRole::Grid => "grid",
                ViewRole::Thumbnail => "thumbnail",
                ViewRole::Hidden => "hidden",
            };
            badges.push(Badge::new(role, Tone::Plain));
        }
    }
    let person = match &stream.of {
        StreamOf::Voice(client) | StreamOf::ShareSound(client) => Some(client),
        StreamOf::Video(tile) => Some(&tile.client),
        _ => None,
    };
    let (title, sub) = match person {
        Some(client) => (model.debug_name(client), Some(kind.label)),
        None => (kind.label.to_owned(), None),
    };
    Card {
        of: stream.of.clone(),
        title,
        kind: sub,
        badges,
        warnings: warnings(stream),
        charts: charts(stream, kind),
        counters: counters(stream, kind),
    }
}
