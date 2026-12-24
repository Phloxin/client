// What the streams of the call are doing, for the debug views: read from the reports the engines
// make once a second anyway. There is a `Gathering` only while somebody looks, and only then does the
// call hand those reports on (`DebugNews`); nothing is counted or measured for it.

use std::{collections::HashMap, time::Duration};

use pylon_call_api::{ClientId, DebugStats, Figure, StreamOf, StreamStats, TileKey, VideoSource};
use pylon_media::{MicStats, RecvStats, SinkId, SinkStats, Stats, video::watch::WatchedRow};
use pylon_voice_playout::PlayoutStats;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};

/// How often the figures are told.
const INTERVAL: Duration = Duration::from_secs(1);

/// What every voice and every stream's sound is coded with.
const SOUND_CODEC: &str = "Opus";

/// A report of the call's engines, handed on whole while somebody looks.
#[derive(Debug, Clone)]
pub(crate) enum DebugNews {
    /// The voice server this session is on.
    Server(String),
    Mic(Box<MicStats>),
    /// Our share's engine, or our camera's.
    Sending(VideoSource, Box<Stats>),
    /// The sounds received, and how long the receiving session has been open.
    Sounds {
        ms_since_open: u64,
        sounds: Vec<ReceivedSound>,
    },
    /// What the playback made of one of them.
    Played(SinkId, Box<PlayoutStats>),
}

/// A sound received, and whose it is.
#[derive(Debug, Clone)]
pub(crate) struct ReceivedSound {
    pub sender: ClientId,
    /// It belongs to a share; else it is a microphone.
    pub of_share: bool,
    pub stats: SinkStats,
}

/// The sounds in a report that are known by their sink.
pub(crate) fn received_sounds(
    stats: &RecvStats,
    whose: impl Fn(SinkId) -> Option<(ClientId, bool)>,
) -> DebugNews {
    let sounds = stats.sinks.iter().filter_map(|sink| {
        let (sender, of_share) = whose(sink.sink)?;
        Some(ReceivedSound {
            sender,
            of_share,
            stats: sink.clone(),
        })
    });
    DebugNews::Sounds {
        ms_since_open: stats.ms_since_open,
        sounds: sounds.collect(),
    }
}

/// The last report of our share's engine or our camera's.
#[derive(Debug)]
struct Sent {
    stats: Box<Stats>,
    /// The pictures sent a second, over the time since the report before.
    fps: Option<f64>,
}

/// The last reports, for as long as somebody looks.
#[derive(Debug)]
pub(crate) struct Gathering {
    tick: Interval,
    server: String,
    mic: Option<Box<MicStats>>,
    share: Option<Sent>,
    camera: Option<Sent>,
    /// Each with the thousands of bits a second that came since the report before.
    sounds: Vec<(ReceivedSound, Option<f64>)>,
    sounds_at_ms: u64,
    played: HashMap<SinkId, Box<PlayoutStats>>,
    videos: Vec<(TileKey, WatchedRow)>,
}

impl Gathering {
    pub fn new() -> Self {
        let mut tick = interval_at(Instant::now() + INTERVAL, INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            tick,
            server: String::new(),
            mic: None,
            share: None,
            camera: None,
            sounds: Vec::new(),
            sounds_at_ms: 0,
            played: HashMap::new(),
            videos: Vec::new(),
        }
    }

    /// Waits until the figures are due. Without anybody who looks they never are. Cancel-safe.
    pub async fn due(gathering: &mut Option<Self>) {
        match gathering {
            Some(gathering) => {
                gathering.tick.tick().await;
            }
            None => std::future::pending().await,
        }
    }

    /// The connection dropped, or the call is over: what was measured before says nothing of now.
    pub fn clear(&mut self) {
        self.mic = None;
        self.share = None;
        self.camera = None;
        self.sounds.clear();
        self.played.clear();
        self.videos.clear();
    }

    pub fn call_ended(&mut self) {
        self.clear();
        self.server.clear();
    }

    pub fn news(&mut self, news: DebugNews) {
        match news {
            DebugNews::Server(url) => self.server = origin(&url).to_owned(),
            DebugNews::Mic(stats) => self.mic = Some(stats),
            DebugNews::Sending(source, stats) => {
                let slot = match source {
                    VideoSource::Screen => &mut self.share,
                    VideoSource::Camera => &mut self.camera,
                };
                let before = slot.take();
                let fps = before.and_then(|before| {
                    per_second(
                        (before.stats.ms_since_open, before.stats.frames_sent),
                        (stats.ms_since_open, stats.frames_sent),
                    )
                });
                *slot = Some(Sent { stats, fps });
            }
            DebugNews::Sounds {
                ms_since_open,
                sounds,
            } => {
                let before = std::mem::take(&mut self.sounds);
                self.sounds = sounds
                    .into_iter()
                    .map(|sound| {
                        let same = |(old, _): &&(ReceivedSound, Option<f64>)| {
                            old.stats.sink == sound.stats.sink
                        };
                        let kbps = before.iter().find(same).and_then(|(old, _)| {
                            per_second(
                                (self.sounds_at_ms, old.stats.bytes),
                                (ms_since_open, sound.stats.bytes),
                            )
                            .map(|bytes| bytes * 8.0 / 1000.0)
                        });
                        (sound, kbps)
                    })
                    .collect();
                self.sounds_at_ms = ms_since_open;
                let here = |sink: &SinkId| self.sounds.iter().any(|(s, _)| s.stats.sink == *sink);
                self.played.retain(|sink, _| here(sink));
            }
            DebugNews::Played(sink, stats) => {
                self.played.insert(sink, stats);
            }
        }
    }

    /// The watched videos of the last second.
    pub fn watched(&mut self, videos: Vec<(TileKey, WatchedRow)>) {
        self.videos = videos;
    }

    pub fn video_gone(&mut self, sink: SinkId) {
        self.videos.retain(|(_, row)| row.sink != sink);
    }

    /// Our share or camera is off.
    pub fn sending_ended(&mut self, source: VideoSource) {
        match source {
            VideoSource::Screen => self.share = None,
            VideoSource::Camera => self.camera = None,
        }
    }

    /// Every stream there is news of, ours first. `me` is whose previews are left out: they are
    /// neither sent nor received.
    pub fn stats(&self, me: &ClientId, rtt_ms: Option<f32>) -> DebugStats {
        let mut streams = Vec::new();
        streams.extend(self.mic.as_deref().map(mic_stats));
        if let Some(share) = &self.share {
            streams.push(sent_stats(StreamOf::OurShare, share));
            streams.extend(sent_sound(&share.stats));
        }
        let camera = self.camera.as_ref();
        streams.extend(camera.map(|camera| sent_stats(StreamOf::OurCamera, camera)));
        for (sound, kbps) in &self.sounds {
            let played = self.played.get(&sound.stats.sink).map(Box::as_ref);
            streams.push(sound_stats(sound, *kbps, played));
        }
        let videos = self.videos.iter().filter(|(tile, _)| &tile.client != me);
        streams.extend(videos.map(|(tile, row)| video_stats(tile, row, self.hold_of(tile))));
        DebugStats {
            server: self.server.clone(),
            rtt_ms,
            streams,
        }
    }

    /// How much of the delay of a share's sound is there to hold it to its picture.
    fn hold_of(&self, tile: &TileKey) -> Option<f64> {
        if tile.source != VideoSource::Screen {
            return None;
        }
        let of_tile = |sound: &ReceivedSound| sound.of_share && sound.sender == tile.client;
        let (sound, _) = self.sounds.iter().find(|(sound, _)| of_tile(sound))?;
        let played = self.played.get(&sound.stats.sink)?;
        Some(f64::from(played.hold_ms))
    }
}

/// A socket's address without what is asked of it.
fn origin(url: &str) -> &str {
    let host = url.find("://").map_or(0, |at| at + 3);
    let end = url[host..].find('/').map_or(url.len(), |at| host + at);
    &url[..end]
}

/// How much a counter grew in a second between two readings, each with its time in milliseconds.
/// `None` when no time passed, or when it is another counter that started again.
fn per_second(before: (u64, u64), now: (u64, u64)) -> Option<f64> {
    let ms = now.0.checked_sub(before.0).filter(|ms| *ms > 0)?;
    let grown = now.1.checked_sub(before.1)?;
    Some(grown as f64 * 1000.0 / ms as f64)
}

/// A stream's figures, those without a source left out.
fn stream(
    of: StreamOf,
    codec: &str,
    coder: Option<String>,
    hardware: Option<bool>,
    figures: impl IntoIterator<Item = (Figure, Option<f64>)>,
) -> StreamStats {
    let known = |(figure, value): (Figure, Option<f64>)| {
        value.filter(|v| v.is_finite()).map(|value| (figure, value))
    };
    StreamStats {
        of,
        codec: codec.to_owned(),
        coder,
        hardware,
        figures: figures.into_iter().filter_map(known).collect(),
    }
}

fn count(value: u64) -> Option<f64> {
    Some(value as f64)
}

fn kbps(bps: u64) -> f64 {
    bps as f64 / 1000.0
}

fn mic_stats(stats: &MicStats) -> StreamStats {
    let figures = [
        (Figure::Kbps, Some(kbps(stats.bitrate_bps))),
        (Figure::EncodeMs, stats.encode_ms_median),
        (Figure::Rtt, stats.rtt_ms),
        (Figure::LossShare, stats.loss_fraction.map(f64::from)),
        (Figure::Lost, stats.packets_lost.and_then(count)),
        (Figure::JitterMs, stats.jitter_ms),
    ];
    stream(StreamOf::OurMic, SOUND_CODEC, None, None, figures)
}

fn sent_stats(of: StreamOf, sent: &Sent) -> StreamStats {
    let stats = &sent.stats;
    let skipped = stats.frames_skipped_backlog + stats.frames_skipped_rate;
    let figures = [
        (Figure::Kbps, stats.encoder_output_bps.map(kbps)),
        (
            Figure::AvailableKbps,
            stats.bandwidth_estimate_bps.map(kbps),
        ),
        (Figure::Fps, sent.fps),
        (Figure::Width, stats.encoded_width.map(f64::from)),
        (Figure::Height, stats.encoded_height.map(f64::from)),
        (Figure::EncodeMs, stats.encode_ms_median),
        (Figure::Rtt, stats.rtt_ms),
        (Figure::LossShare, stats.loss_fraction.map(f64::from)),
        (Figure::Nacks, count(stats.nacks)),
        (Figure::Plis, count(stats.plis)),
        (Figure::KeyFrames, count(stats.key_frames_sent)),
        (Figure::FramesSkipped, count(skipped)),
        (Figure::GapP95Ms, stats.frame_interval_ms_p95),
    ];
    let encoder = stats.encoder.map(str::to_owned);
    stream(of, stats.codec, encoder, stats.hardware, figures)
}

/// The sound a share's engine sends with it, while it does.
fn sent_sound(stats: &Stats) -> Option<StreamStats> {
    let audio = stats.audio.as_ref()?;
    let figures = [
        (Figure::Kbps, Some(kbps(audio.bitrate_bps))),
        (Figure::EncodeMs, audio.encode_ms_median),
    ];
    Some(stream(
        StreamOf::OurShareSound,
        SOUND_CODEC,
        None,
        None,
        figures,
    ))
}

fn sound_stats(
    sound: &ReceivedSound,
    kbps: Option<f64>,
    played: Option<&PlayoutStats>,
) -> StreamStats {
    let stats = &sound.stats;
    let of_playout = |read: fn(&PlayoutStats) -> f64| played.map(read);
    let hold = of_playout(|p| f64::from(p.hold_ms)).filter(|_| sound.of_share);
    let figures = [
        (Figure::Kbps, kbps),
        (Figure::LossShare, stats.loss_fraction.map(f64::from)),
        (Figure::Lost, of_playout(|p| p.lost as f64)),
        (Figure::Nacks, count(stats.nacks)),
        (Figure::JitterMs, of_playout(|p| f64::from(p.jitter_ms))),
        (
            Figure::BufferMs,
            of_playout(|p| f64::from(p.current_delay_ms)),
        ),
        (Figure::ConcealedMs, of_playout(|p| p.concealed_ms)),
        (Figure::SyncHoldMs, hold),
    ];
    let of = if sound.of_share {
        StreamOf::ShareSound(sound.sender.clone())
    } else {
        StreamOf::Voice(sound.sender.clone())
    };
    stream(of, SOUND_CODEC, None, None, figures)
}

fn video_stats(tile: &TileKey, row: &WatchedRow, hold_ms: Option<f64>) -> StreamStats {
    let dropped = &row.frames_dropped;
    let figures = [
        (Figure::Kbps, Some(kbps(row.bitrate_bps))),
        (Figure::Fps, Some(row.presented_fps)),
        (Figure::Width, row.width.map(f64::from)),
        (Figure::Height, row.height.map(f64::from)),
        (Figure::DecodeMs, row.decode_ms_median),
        (Figure::LossShare, row.loss_fraction.map(f64::from)),
        (Figure::Lost, count(row.packets_lost)),
        (Figure::Nacks, count(row.nacks)),
        (Figure::Plis, count(row.plis)),
        (Figure::KeyFrames, count(row.key_frames)),
        (Figure::Decoded, count(row.frames_decoded)),
        (Figure::Presented, count(row.frames_presented)),
        (Figure::DroppedIncomplete, count(dropped.incomplete)),
        (Figure::DroppedBehind, count(dropped.behind)),
        (Figure::DroppedDecode, count(dropped.decode)),
        (Figure::DroppedLate, count(dropped.late)),
        (Figure::DroppedNoSurface, count(dropped.no_surface)),
        (Figure::SyncOffsetMs, row.sync_offset_ms),
        (Figure::SyncHoldMs, hold_ms),
        (Figure::JitterMs, Some(row.jitter_ms)),
        (Figure::BufferMs, row.buffer_delay_ms),
    ];
    stream(
        StreamOf::Video(tile.clone()),
        row.codec.name(),
        row.decoder.clone(),
        row.hardware,
        figures,
    )
}

#[cfg(test)]
mod tests;
