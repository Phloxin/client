//! Made-up figures of the streams of a call, for the debug views: the same for the same second, and
//! moving as such figures do.

use std::{
    f64::consts::TAU,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::{CH_GENERAL, CLIENT_ANA, CLIENT_MIA, chat::Seed};
use pylon_call_api::{
    ClientEvent, DebugStats, EventSink, Figure, ShareState, SinkId, StreamOf, StreamStats, TileKey,
    VideoSource, WatchState,
};
use pylon_client_state::{
    Action, DebugAction, TabAction,
    chat::layout::{Content, Side},
};

/// Around `middle`, up to `by` away, coming round in `period` seconds.
fn wave(second: u64, middle: f64, by: f64, period: f64) -> f64 {
    let at = second as f64;
    middle + by * (0.7 * (at * TAU / period).sin() + 0.3 * (at * 2.4).sin())
}

fn stream(
    of: StreamOf,
    codec: &str,
    coder: Option<(&str, bool)>,
    figures: &[(Figure, f64)],
) -> StreamStats {
    StreamStats {
        of,
        codec: codec.into(),
        coder: coder.map(|(name, _)| name.into()),
        hardware: coder.map(|(_, hardware)| hardware),
        figures: figures.iter().copied().collect(),
    }
}

/// The figures of one second: what we share with its sound, mia's screen with its sound, and three
/// microphones, of which ana's comes over a poor connection.
pub(super) fn at(second: u64) -> DebugStats {
    use Figure::*;
    let count = |each: u64| (second * each) as f64;
    // A hiccup every fifty seconds.
    let hiccups = (second / 50) as f64;
    let hiccup = second % 50 < 3;
    let rtt = wave(second, 24.0, 5.0, 37.0);
    let voice = |client: u64, jitter: f64, concealed: f64| {
        stream(
            StreamOf::Voice(client.into()),
            "Opus",
            None,
            &[
                (Kbps, wave(second, 62.0, 8.0, 9.0)),
                (LossShare, 0.0),
                (Lost, hiccups * 4.0),
                (Nacks, 0.0),
                (JitterMs, jitter),
                (BufferMs, 40.0 + jitter),
                (ConcealedMs, concealed),
            ],
        )
    };
    let fps = if hiccup {
        51.0
    } else {
        wave(second, 59.6, 0.4, 13.0)
    };
    let streams = vec![
        stream(
            StreamOf::OurMic,
            "Opus",
            None,
            &[
                (Kbps, wave(second, 64.0, 6.0, 7.0)),
                (EncodeMs, wave(second, 0.21, 0.03, 11.0)),
                (Rtt, rtt),
                (LossShare, 0.0),
                (Lost, 2.0),
                (JitterMs, wave(second, 1.6, 0.6, 17.0)),
            ],
        ),
        stream(
            StreamOf::OurShare,
            "AV1",
            Some(("av1_vaapi", true)),
            &[
                (Kbps, wave(second, 7800.0, 1200.0, 41.0)),
                (AvailableKbps, wave(second, 14_500.0, 900.0, 53.0)),
                (Fps, fps),
                (Width, 2560.0),
                (Height, 1440.0),
                (EncodeMs, wave(second, 3.2, 0.6, 19.0)),
                (Rtt, rtt),
                (LossShare, if hiccup { 0.012 } else { 0.0 }),
                (Nacks, hiccups * 3.0),
                (Plis, 1.0),
                (KeyFrames, 2.0),
                (FramesSkipped, hiccups * 5.0),
                (GapP95Ms, 17.4),
            ],
        ),
        stream(
            StreamOf::OurShareSound,
            "Opus",
            None,
            &[
                (Kbps, wave(second, 128.0, 10.0, 15.0)),
                (EncodeMs, wave(second, 0.35, 0.05, 11.0)),
            ],
        ),
        voice(CLIENT_MIA, wave(second, 4.0, 1.5, 21.0), hiccups * 40.0),
        voice(CLIENT_ANA, wave(second, 38.0, 9.0, 33.0), count(24)),
        stream(
            StreamOf::Video(TileKey {
                client: CLIENT_MIA.into(),
                source: VideoSource::Screen,
            }),
            "H264",
            Some(("h264_vaapi", true)),
            &[
                (Kbps, wave(second, 6100.0, 900.0, 29.0)),
                (Fps, fps),
                (Width, 1920.0),
                (Height, 1080.0),
                (DecodeMs, wave(second, 2.1, 0.4, 23.0)),
                (LossShare, 0.0),
                (Lost, hiccups * 2.0),
                (Nacks, hiccups * 6.0),
                (Plis, 1.0),
                (KeyFrames, 2.0),
                (Decoded, count(60)),
                (Presented, count(60) - hiccups * 7.0),
                (DroppedIncomplete, 0.0),
                (DroppedBehind, 0.0),
                (DroppedDecode, 0.0),
                (DroppedLate, hiccups * 7.0),
                (DroppedNoSurface, 0.0),
                (SyncOffsetMs, wave(second, 1.0, 5.0, 31.0)),
                (SyncHoldMs, 22.0),
                (JitterMs, wave(second, 2.4, 1.1, 14.0)),
                (BufferMs, wave(second, 46.0, 9.0, 27.0)),
            ],
        ),
        stream(
            StreamOf::ShareSound(CLIENT_MIA.into()),
            "Opus",
            None,
            &[
                (Kbps, wave(second, 126.0, 9.0, 25.0)),
                (Lost, hiccups * 3.0),
                (JitterMs, wave(second, 3.1, 1.0, 19.0)),
                (BufferMs, wave(second, 58.0, 6.0, 27.0)),
                (ConcealedMs, hiccups * 30.0),
                (SyncHoldMs, 22.0),
            ],
        ),
    ];
    DebugStats {
        server: "wss://voice.example:3100".into(),
        rtt_ms: Some(rtt as f32),
        streams,
    }
}

/// Tells the figures of a second every second, until it is dropped.
pub(super) struct Telling(Arc<AtomicBool>);

impl Telling {
    pub fn to(events: EventSink) -> Self {
        let figures = |second| ClientEvent::DebugStats(Arc::new(at(second)));
        Self::every(Duration::from_secs(1), figures, events)
    }

    /// Says `what` once in each `period`, with how many times it was said before.
    pub fn every(
        period: Duration,
        what: impl Fn(u64) -> ClientEvent + Send + 'static,
        events: EventSink,
    ) -> Self {
        let on = Arc::new(AtomicBool::new(true));
        let still = Arc::clone(&on);
        std::thread::spawn(move || {
            for before in 0.. {
                std::thread::sleep(period);
                if !still.load(Ordering::Acquire) {
                    return;
                }
                events(what(before));
            }
        });
        Self(on)
    }
}

impl Drop for Telling {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// How long the figures were looked at when a preset opens.
const LOOKED: u64 = 119;

/// Somebody has been looking at the figures for two minutes.
pub(super) fn looked_at(seed: &mut Seed<'_>, unix_ms: u64) {
    let model = &mut *seed.model;
    for second in 0..=LOOKED {
        // Each second's figures have the time of this clock.
        let _ = model.tick(seed.now, unix_ms - (LOOKED - second) * 1000);
        let _ = model.event(ClientEvent::DebugStats(Arc::new(at(second))), seed.now);
    }
}

/// Our own screen, which we see ourselves.
pub(super) fn share(seed: &mut Seed<'_>) {
    seed.event(ClientEvent::Share(ShareState::Live {
        paused: false,
        options: None,
        preview: Some(SinkId(9)),
        codec: "AV1".into(),
        hardware: true,
        width: 2560,
        height: 1440,
    }));
}

/// The stage with the box on its large tile, and the Connection Info tab beside it. With `ours` that
/// tile is our own screen, else mia's.
pub(super) fn boxes(seed: &mut Seed<'_>, ours: bool, unix_ms: u64) {
    if ours {
        share(seed);
        let mut videos = seed.model.core.video.clone();
        for video in &mut videos {
            (video.watch, video.sink) = (WatchState::No, None);
        }
        seed.event(ClientEvent::Video(videos));
    }
    let mut settings = (*seed.model.core.settings).clone();
    settings.video.debug_info = true;
    seed.event(ClientEvent::Settings(Arc::new(settings)));
    let streams = Content::Streams(CH_GENERAL.into());
    seed.act(Action::Tabs(TabAction::Open(streams)));
    seed.act(Action::Debug(DebugAction::OpenConnectionInfo));
    let info = seed.model.chat.layout.active_tab().map(|tab| tab.id);
    if let Some(tab) = info {
        let side = Side::Right;
        seed.act(Action::Tabs(TabAction::Split { tab, side }));
    }
    looked_at(seed, unix_ms);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn the_figures_are_told_until_nobody_looks() {
        let (told, heard) = mpsc::channel();
        let telling = Telling::to(Arc::new(move |event| {
            let _ = told.send(event);
        }));
        let first = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(first, ClientEvent::DebugStats(stats) if *stats == at(0)));
        drop(telling);
        // Its thread ends, and with it the other end.
        while heard.recv_timeout(Duration::from_secs(5)).is_ok() {}
        let end = heard.try_recv();
        assert!(matches!(end, Err(mpsc::TryRecvError::Disconnected)));
    }
}
