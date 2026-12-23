// A call's watched video, for a program that owns the output its pictures go to: each watched
// sink's pictures, as the receive session hands them out, go to a `DecodeStage` of their own, whose
// decoded pictures go to the call's one `Presenter`, which hands each out at its moment to the one
// output it was started with. What the stages tell comes back on a channel that the owner reads on
// its own thread and hands to `notice`, which says what to act on: a decoder opened, a key frame
// to ask the sender for, a sink that cannot go on. Each notice says which instance of its sink it
// is from, so that one told by a sink removed meanwhile never touches a later sink of the same id.
// The receive session stays the owner's: nothing here adds or removes its sinks or asks it for a
// key frame.
//
// The call's GPU device opens at its first sink, on a thread of its own within `GPU_DEADLINE`, and
// every sink's decoder shares it. An open that timed out is remembered: every later sink of the
// call is refused at once with the same text and no thread is started for it, since a driver that
// hung once is likely to hang again. A lost device is dropped (its sinks fail with it) and the next
// sink opens a new one. A device that came with the output is never replaced here, since that output
// shows no other's surfaces: once it is lost every later sink is refused, until the owner starts anew
// with a new output and its device. A sink that fails is taken down at once and keeps its last figures, marked
// failed, until its owner removes it. Nothing here waits without a deadline: the presenter's own
// waits are bounded, and a stage, whose decoder may be stuck in a driver, is stopped on a thread of
// its own.

use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

use serde::{Serialize, Serializer};

use crate::{
    DecryptDrops, Error, ReceivedFrame, RecvCodec, RecvStats, SinkId, VideoSinkFailure, VideoSinkStats,
    video::{
        decode::{DecodeAdapter, DecodeFailure, DecodeNotice, DecodePolicy, DecodeProbe, DecodeStage, DecodedFrame, DecoderInfo, GpuDevice, SurfaceLayout, TestFailure, probe_with},
        present::{Follow, FrameOutput, PresentStats, Presenter, SyncInputs},
    },
};

#[cfg(test)]
mod tests;

/// How long the GPU is waited for when the call's device is opened or the probe asked: a driver
/// that hangs there must not hold the program that asked.
pub const GPU_DEADLINE: Duration = Duration::from_secs(2);

/// What a video sink carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoKind {
    Webcam,
    /// A share.
    Stream,
}

/// What an audio sink carries, as what pictures follow sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioKind {
    Microphone,
    /// A share's sound.
    StreamAudio,
}

/// An audio sink of the call, as what pictures follow sees it.
#[derive(Clone, Copy, Debug)]
pub struct AudioView<'a> {
    pub id: SinkId,
    pub client: u64,
    pub kind: AudioKind,
    pub stream_key: Option<&'a str>,
}

/// A sink to watch: what the receive session's `add_video_sink` gave for it, and whose it is.
pub struct WatchedSink {
    pub id: SinkId,
    pub codec: RecvCodec,
    pub spatial_layers: u8,
    pub frames: Receiver<ReceivedFrame>,
    pub kind: VideoKind,
    /// The sender's client id.
    pub client: u64,
    /// A share's stream key, which its sound carries too.
    pub stream_key: Option<String>,
}

/// Why a sink cannot go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SinkFailure {
    /// No decoder here can decode it.
    Decoder,
    /// What comes is not what is decoded here.
    Stream,
    /// No surface can be made for it (the device lost, out of memory).
    Surfaces,
    /// A thread of it ended, or a decode did not come back in time.
    Internal,
}

/// What a watched sink's stage told, and which instance of the sink told it: a sink removed and
/// added again under the same id is another instance, and what the one before told is not its.
#[derive(Debug)]
pub struct WatchNotice {
    generation: u64,
    notice: DecodeNotice,
}

/// What the owner acts on, from `notice` or `receive_failed`.
#[derive(Clone, Debug, PartialEq)]
pub enum VideoEvent {
    /// A decoder decoded the sink's first picture, or took the sink over.
    Opened { sink: SinkId, codec: RecvCodec, decoder: DecoderInfo },
    /// The sink's decoder waits for a key picture: ask its sender for one
    /// (`RecvSession::request_key_frame`).
    KeyFrameWanted(SinkId),
    /// The sink was taken down: remove it from the receive session. Its figures stay, marked failed.
    Failed { sink: SinkId, reason: SinkFailure, message: String },
}

/// What a call's watched video is decoded and presented with.
pub struct WatchParams {
    /// What this machine decodes (the decode probe's answer, `probe_within`): a codec it lists
    /// neither way is refused, and a stream with spatial layers is decoded only in software.
    pub decodes: DecodeProbe,
    /// The layout the device's surfaces are made in: what the output can read.
    pub layout: SurfaceLayout,
    /// The GPU the pictures are decoded on.
    pub adapter: DecodeAdapter,
    /// The sounds played and the senders' reports, which pictures are held to.
    pub sync: SyncInputs,
    /// The clock of `timestamp_us`: the process's start.
    pub epoch: Instant,
}

/// The pictures dropped of a sink, by where and why.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FramesDropped {
    /// Packets of them never came within their repair window, or they came while the sink waited
    /// for a key picture.
    pub incomplete: u64,
    /// The decoder's queue and the sink's backlog behind it were full.
    pub behind: u64,
    /// They failed to decode, gave no picture, or were skipped after a failure.
    pub decode: u64,
    /// Every surface of the sink was out.
    pub no_surface: u64,
    /// The presenter had no room for them, or they were past their time and superseded.
    pub late: u64,
}

/// One sink's figures: the receiving, the decoding and the presenting joined.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WatchedRow {
    pub sink: SinkId,
    pub kind: VideoKind,
    #[serde(serialize_with = "as_text")]
    pub client: u64,
    pub stream_key: Option<String>,
    pub codec: RecvCodec,
    /// What its pictures follow: `own`, `sound` (a share's sound) or `voice` (a webcam's owner's),
    /// and that audio sink.
    pub follows: &'static str,
    pub follows_sink: Option<SinkId>,
    /// The decoder in use, once one decoded a picture.
    pub decoder: Option<String>,
    pub hardware: Option<bool>,
    pub failed: Option<SinkFailure>,
    /// The last picture presented.
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub packets: u64,
    pub bytes: u64,
    pub bitrate_bps: u64,
    pub packets_lost: u64,
    pub loss_fraction: Option<f32>,
    pub nacks: u64,
    pub plis: u64,
    pub key_frames: u64,
    pub decrypt_drops: DecryptDrops,
    pub frames_received: u64,
    pub frames_decoded: u64,
    pub frames_presented: u64,
    pub frames_dropped: FramesDropped,
    pub received_fps: f64,
    pub decoded_fps: f64,
    pub presented_fps: f64,
    pub jitter_ms: f64,
    pub buffer_delay_ms: Option<f64>,
    pub decode_ms_median: Option<f64>,
    pub decode_ms_max: Option<f64>,
    pub sync_offset_ms: Option<f64>,
    /// The sink's surfaces out now: held by the presenter or the output.
    pub surfaces_held: u32,
}

/// A client id as text: ids pass 2^53, which a JSON reader may take as a double.
fn as_text<S: Serializer>(client: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(client)
}

/// What opens the call's GPU device.
type DeviceOpener = Arc<dyn Fn() -> Result<GpuDevice, DecodeFailure> + Send + Sync>;

/// The figures of a sink's pictures as they came, between two of the receive session's reports.
#[derive(Default)]
struct Rates {
    /// The last report's time (the session's `ms_since_open`), pictures and bytes.
    last: Option<(u64, u64, u64)>,
    received_fps: f64,
    bitrate_bps: u64,
}

/// One watched sink.
struct Sink {
    id: SinkId,
    kind: VideoKind,
    client: u64,
    stream_key: Option<String>,
    codec: RecvCodec,
    follow: Follow,
    /// Which instance of its id it is: what its stage tells carries it.
    generation: u64,
    /// When it was added: its first second's rates count from here.
    added: Instant,
    stage: Option<DecodeStage>,
    decoder: Option<DecoderInfo>,
    failed: Option<SinkFailure>,
    rates: Rates,
    /// The stage's pictures decoded when the figures were last taken, and when.
    decoded: Option<(Instant, u64)>,
    /// The presenter's last answer for it: what its presented figures stay at while the presenter
    /// does not answer in time.
    present: Option<PresentStats>,
    /// The row last taken; what a failed sink gives from then on.
    last: Option<WatchedRow>,
}

/// A call's watched video.
pub struct WatchedVideo {
    decodes: DecodeProbe,
    presenter: Option<Presenter>,
    open: DeviceOpener,
    /// How long an open of the device is waited for.
    deadline: Duration,
    device: Option<GpuDevice>,
    /// `device` came with the output: it is kept when it is lost, and no other is opened.
    given: bool,
    /// Set once opening the call's device timed out: every later sink of the call is refused at
    /// once with the same text, without starting another thread.
    device_timed_out: Option<String>,
    /// Where the stages' notices go; let go at `close`, so that the owner's end hears the channel
    /// close once the stages still stopping have let go of theirs.
    notices: Option<Sender<WatchNotice>>,
    /// The generation the next sink added gets.
    next_generation: u64,
    sinks: Vec<Sink>,
}

/// What this machine decodes on `adapter`, with surfaces in `layout` (the decode probe), asked on a
/// thread of its own and waited for at most `within`; `None` when it has not come back by then, the
/// thread left behind.
pub fn probe_within(layout: SurfaceLayout, adapter: &DecodeAdapter, within: Duration) -> Option<DecodeProbe> {
    let adapter = adapter.clone();
    within_deadline(within, "pylon-media decode probe", move || probe_with(layout, &adapter))
}

/// Why the GPU device does not open on `adapter` with surfaces in `layout`, asked on a thread of its
/// own and waited for at most `within`; `None` when it opens (it is let go at once). For a probe
/// that found no surface, whose own reason only goes to the log: the device's refusal names what
/// was wrong with the adapter (on Windows, the adapters DXGI lists when the one named is not
/// among them).
pub fn open_error_within(layout: SurfaceLayout, adapter: &DecodeAdapter, within: Duration) -> Option<String> {
    let adapter = adapter.clone();
    match within_deadline(within, "pylon-media gpu device", move || GpuDevice::open_on(layout, &adapter).map(drop)) {
        None => Some(format!("the GPU device did not open within {} ms", within.as_millis())),
        Some(Ok(())) => None,
        Some(Err(failure)) => Some(decode_failure(failure).1),
    }
}

/// Runs `work` on a thread of its own and waits for it at most `within`; `None` when it has not
/// come back by then, the thread left behind.
fn within_deadline<T: Send + 'static>(within: Duration, name: &str, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (done, answer) = mpsc::channel();
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = done.send(work());
    });
    if let Err(error) = spawned {
        tracing::error!(%error, name, "no thread for a question with a deadline");
        return None;
    }
    answer.recv_timeout(within).ok()
}

impl WatchedVideo {
    /// Starts the call's presenter on `output`. What the sinks' stages tell comes on the receiver
    /// handed back: give each to `notice`, on the owner's thread.
    pub fn start(params: WatchParams, output: Box<dyn FrameOutput<DecodedFrame>>) -> Result<(WatchedVideo, Receiver<WatchNotice>), Error> {
        Self::start_with_device(params, output, None)
    }

    /// As `start`, optionally seeding a pre-opened unified `GpuDevice` shared with an in-process
    /// native video layer.
    pub fn start_with_device(
        params: WatchParams,
        output: Box<dyn FrameOutput<DecodedFrame>>,
        device: Option<GpuDevice>,
    ) -> Result<(WatchedVideo, Receiver<WatchNotice>), Error> {
        let WatchParams { decodes, layout, adapter, sync, epoch } = params;
        let presenter = Presenter::start(output, sync, epoch)?;
        let (notices, told) = mpsc::channel();
        let open: DeviceOpener = Arc::new(move || GpuDevice::open_on(layout, &adapter));
        let video = WatchedVideo {
            decodes,
            presenter: Some(presenter),
            open,
            deadline: GPU_DEADLINE,
            given: device.is_some(),
            device,
            device_timed_out: None,
            notices: Some(notices),
            next_generation: 0,
            sinks: Vec::new(),
        };
        Ok((video, told))
    }

    /// The active GPU device shared by watched sinks, once opened.
    pub fn device_handle(&self) -> Option<GpuDevice> {
        self.device.clone()
    }

    /// The presenter's display-feedback receiver, if the presenter is running.
    pub fn feedback(&self) -> Option<Arc<dyn pylon_video_output::PresentationFeedback>> {
        self.presenter.as_ref().map(Presenter::feedback)
    }

    /// Whether the presenter thread caught a panic and exited (Ruling 85).
    pub fn presenter_panicked(&self) -> bool {
        self.presenter.as_ref().is_some_and(Presenter::panicked)
    }

    /// Opens the call's device with `open`, waiting for it at most `deadline`.
    #[cfg(test)]
    fn with_opener(mut self, open: DeviceOpener, deadline: Duration) -> WatchedVideo {
        self.open = open;
        self.deadline = deadline;
        self
    }

    /// `notice` as the stage of the sink it names now would tell it.
    #[cfg(test)]
    fn told(&self, notice: DecodeNotice) -> WatchNotice {
        let sink = match &notice {
            DecodeNotice::Opened { sink, .. } | DecodeNotice::KeyFrameWanted(sink) | DecodeNotice::Failed { sink, .. } => *sink,
        };
        let generation = self.sinks.iter().find(|watched| watched.id == sink).map_or(u64::MAX, |watched| watched.generation);
        WatchNotice { generation, notice }
    }

    /// Every sink watched, failed or not, in the order added.
    pub fn watched(&self) -> Vec<SinkId> {
        self.sinks.iter().map(|sink| sink.id).collect()
    }

    /// Whether sink `id` is watched, failed or not.
    pub fn has(&self, id: SinkId) -> bool {
        self.sinks.iter().any(|sink| sink.id == id)
    }

    /// Whether a watched picture follows the sound of audio sink `id`.
    pub fn holds(&self, id: SinkId) -> bool {
        self.sinks.iter().any(|sink| sink.failed.is_none() && sink.follow == Follow::Sound { audio: id })
    }

    /// Whether a stream of `codec` with `spatial_layers` is decoded here: whether hardware may be
    /// tried (one spatial layer, and the GPU decodes the codec), or why no decoder here takes it
    /// (no surface can be made, the codec is not decoded, or it has spatial layers and no software
    /// decoder).
    pub fn decodable(&self, codec: RecvCodec, spatial_layers: u8) -> Result<bool, String> {
        decodable(&self.decodes, codec, spatial_layers)
    }

    /// The call's GPU device: the one there is, unless lost; else a new one, opened within the
    /// deadline. Once an open times out, the call remembers it and refuses later sinks at once, as
    /// it does once a device that came with the output is lost.
    fn device(&mut self) -> Result<GpuDevice, String> {
        if let Some(message) = &self.device_timed_out {
            return Err(message.clone());
        }
        if self.device.as_ref().is_some_and(GpuDevice::unusable) {
            if self.given {
                return Err("the GPU device that came with the output is lost or stuck".into());
            }
            tracing::warn!("the GPU device is unusable (lost or stuck): a new one opens for the next sinks");
            self.device = None;
        }
        if let Some(device) = &self.device {
            return Ok(device.clone());
        }
        let open = self.open.clone();
        let Some(opened) = within_deadline(self.deadline, "pylon-media gpu device", move || open()) else {
            let message = format!("the GPU device did not open within {} ms", self.deadline.as_millis());
            self.device_timed_out = Some(message.clone());
            return Err(message);
        };
        let device = opened.map_err(|failure| decode_failure(failure).1)?;
        tracing::info!("GPU device open for the call's watched pictures");
        self.device = Some(device.clone());
        Ok(device)
    }

    /// Starts decoding and presenting `sink`, its pictures following what `audio` says (see
    /// `refollow`). The refusal's text otherwise, nothing started; the sink's pictures are dropped
    /// with it, and its owner removes it from the receive session.
    pub fn add(&mut self, sink: WatchedSink, audio: &[AudioView<'_>]) -> Result<(), String> {
        // Closed: nothing is opened for a sink that cannot be presented.
        let (Some(_), Some(notices)) = (&self.presenter, self.notices.clone()) else {
            return Err("the presenter has stopped".into());
        };
        if self.has(sink.id) {
            return Err(format!("sink {} is watched already", sink.id.0));
        }
        let hardware = self.decodable(sink.codec, sink.spatial_layers)?;
        let follow = follow_of(sink.kind, sink.client, sink.stream_key.as_deref(), audio);
        let device = self.device()?;
        let generation = self.next_generation;
        self.next_generation += 1;
        let told = forward_notices(generation, notices)?;
        let presenter = self.presenter.as_ref().ok_or("the presenter has stopped")?;
        let pictures = presenter.add_sink(sink.id, follow);
        let stage = match DecodeStage::start(sink.id, sink.codec, DecodePolicy { hardware }, device, sink.frames, pictures, told) {
            Ok(stage) => stage,
            Err(failure) => {
                presenter.remove_sink(sink.id);
                return Err(decode_failure(failure).1);
            }
        };
        tracing::info!(
            sink = sink.id.0,
            client = sink.client,
            kind = ?sink.kind,
            codec = sink.codec.name(),
            spatial_layers = sink.spatial_layers,
            hardware,
            ?follow,
            "watched video sink added"
        );
        self.sinks.push(Sink {
            id: sink.id,
            kind: sink.kind,
            client: sink.client,
            stream_key: sink.stream_key,
            codec: sink.codec,
            follow,
            generation,
            added: Instant::now(),
            stage: Some(stage),
            decoder: None,
            failed: None,
            rates: Rates::default(),
            // Its first second's decoding counts from now, as its presenting does.
            decoded: Some((Instant::now(), 0)),
            present: None,
            last: None,
        });
        Ok(())
    }

    /// Stops watching sink `id`, failed or not, and hands back its last row; `None` when it is not
    /// watched. `received` is the receive session's counters of it now, taken before its owner
    /// removes it from the receive session. A failed sink's row is the one it froze with. A live
    /// sink's has its counters as they are now and the rates and times of the last row taken (a
    /// part of a second gives no rate worth keeping); without `received` it is the last row taken
    /// as it was, so that receive counters of then are never joined with decode counters of now.
    pub fn remove(&mut self, id: SinkId, received: Option<&VideoSinkStats>) -> Option<WatchedRow> {
        let at = self.sinks.iter().position(|sink| sink.id == id)?;
        let mut sink = self.sinks.remove(at);
        let row = match sink.failed {
            Some(reason) => failed_row(&sink, reason),
            None => {
                let present = self.presenter.as_ref().and_then(|presenter| presenter.sink_stats(id)).or_else(|| sink.present.clone());
                let row = last_row(&mut sink, received, present.as_ref());
                take_down(self.presenter.as_ref(), &mut sink);
                row
            }
        };
        tracing::info!(sink = id.0, "watched video sink removed");
        Some(row)
    }

    /// Fails sink `id` for `reason` once: its last figures are taken, its pieces go, and its row
    /// stays as it was. What to act on, or nothing for a sink failed already or not watched.
    fn fail(&mut self, received: Option<&RecvStats>, id: SinkId, reason: SinkFailure, message: String) -> Option<VideoEvent> {
        let at = self.sinks.iter().position(|sink| sink.id == id && sink.failed.is_none())?;
        let present = self.presenter.as_ref().and_then(|presenter| presenter.sink_stats(id));
        let receive = received.and_then(|stats| stats.video_sinks.iter().find(|row| row.sink == id));
        let sink = &mut self.sinks[at];
        // A presenter that does not answer in time leaves the presented figures as it last gave them.
        let present = present.or_else(|| sink.present.clone());
        let row = live_row(sink, receive, present.as_ref());
        sink.last = Some(row);
        sink.failed = Some(reason);
        take_down(self.presenter.as_ref(), sink);
        if !self.given && self.device.as_ref().is_some_and(GpuDevice::unusable) {
            tracing::warn!("the GPU device is unusable (lost or stuck): a new one opens for the next sinks");
            self.device = None;
        }
        tracing::warn!(sink = id.0, ?reason, %message, "watched video sink failed");
        Some(VideoEvent::Failed { sink: id, reason, message })
    }

    /// What a stage told: what to act on, if anything. `received` is the receive session's last
    /// report, for the figures a failing sink keeps.
    /// One told by a sink removed since is nothing, whatever sink has its id now.
    pub fn notice(&mut self, notice: WatchNotice, received: Option<&RecvStats>) -> Option<VideoEvent> {
        let WatchNotice { generation, notice } = notice;
        let live = |watched: &Sink, sink: SinkId| watched.id == sink && watched.generation == generation && watched.failed.is_none();
        match notice {
            DecodeNotice::Opened { sink, decoder } => {
                let watched = self.sinks.iter_mut().find(|watched| live(watched, sink))?;
                tracing::info!(sink = sink.0, decoder = %decoder.name, hardware = decoder.hardware, "watched video sink decoding");
                watched.decoder = Some(decoder.clone());
                Some(VideoEvent::Opened { sink, codec: watched.codec, decoder })
            }
            DecodeNotice::KeyFrameWanted(sink) => self.sinks.iter().any(|watched| live(watched, sink)).then_some(VideoEvent::KeyFrameWanted(sink)),
            DecodeNotice::Failed { sink, failure } => {
                if !self.sinks.iter().any(|watched| live(watched, sink)) {
                    return None;
                }
                let (reason, message) = decode_failure(failure);
                self.fail(received, sink, reason, message)
            }
        }
    }

    /// The receive session failed sink `id`: what to act on, if it is a watched sink not failed yet.
    pub fn receive_failed(&mut self, id: SinkId, reason: VideoSinkFailure, message: String, received: Option<&RecvStats>) -> Option<VideoEvent> {
        self.fail(received, id, receive_failure(reason), message)
    }

    /// What each sink follows, from the call's audio sinks now; the presenter is told of each that
    /// changed. Called whenever an audio sink comes or goes.
    pub fn refollow(&mut self, audio: &[AudioView<'_>]) {
        for sink in self.sinks.iter_mut().filter(|sink| sink.failed.is_none()) {
            let follow = follow_of(sink.kind, sink.client, sink.stream_key.as_deref(), audio);
            if follow != sink.follow {
                tracing::debug!(sink = sink.id.0, ?follow, "watched video sink follows");
                sink.follow = follow;
                if let Some(presenter) = &self.presenter {
                    presenter.set_follow(sink.id, follow);
                }
            }
        }
    }

    /// Makes a part of sink `id` fail, as the host's test hook does.
    pub fn test_fail(&self, id: SinkId, part: TestFailure) -> Result<(), String> {
        let sink = self.sinks.iter().find(|sink| sink.id == id).ok_or_else(|| format!("sink {} is not watched", id.0))?;
        let stage = sink.stage.as_ref().ok_or_else(|| format!("sink {} has failed already", id.0))?;
        stage.test_fail(part);
        Ok(())
    }

    /// The receive session's report: the rates of each sink's pictures since its last one, or, at
    /// its first, since the sink was added (its counters start there).
    pub fn received(&mut self, stats: &RecvStats) {
        for sink in &mut self.sinks {
            let Some(row) = stats.video_sinks.iter().find(|row| row.sink == sink.id) else {
                continue;
            };
            let now = (stats.ms_since_open, row.frames_received, row.bytes);
            let since = match sink.rates.last {
                Some((ms, frames, bytes)) => (now.0 > ms).then(|| ((now.0 - ms) as f64 / 1000.0, frames, bytes)),
                None => Some((sink.added.elapsed().as_secs_f64(), 0, 0)),
            };
            if let Some((seconds, frames, bytes)) = since
                && seconds > 0.0
            {
                sink.rates.received_fps = now.1.saturating_sub(frames) as f64 / seconds;
                sink.rates.bitrate_bps = (now.2.saturating_sub(bytes) as f64 * 8.0 / seconds) as u64;
            }
            sink.rates.last = Some(now);
        }
    }

    /// Every sink's row, in the order added, joined with the receive session's last report. The
    /// presenter's rates and times are those since the last call.
    pub fn rows(&mut self, received: Option<&RecvStats>) -> Vec<WatchedRow> {
        let presented = match &self.presenter {
            Some(presenter) if self.sinks.iter().any(|sink| sink.failed.is_none()) => presenter.stats(),
            _ => Vec::new(),
        };
        self.sinks
            .iter_mut()
            .map(|sink| {
                if let Some(reason) = sink.failed {
                    return failed_row(sink, reason);
                }
                let receive = received.and_then(|stats| stats.video_sinks.iter().find(|row| row.sink == sink.id));
                let present = presented.iter().find(|row| row.sink == sink.id).cloned();
                if present.is_some() {
                    sink.present = present.clone();
                }
                // A presenter that does not answer in time leaves the presented figures as it last
                // gave them, not at nothing.
                let present = present.or_else(|| sink.present.clone());
                let row = live_row(sink, receive, present.as_ref());
                sink.last = Some(row.clone());
                row
            })
            .collect()
    }

    /// Stops every sink's pieces and the presenter, and lets the device and the notices' sender go:
    /// nothing is added after this. Nothing is handed to the output after this returns, unless the
    /// presenter was stuck past its deadline, in which case it tells the output nothing more once
    /// it comes back.
    pub fn close(&mut self) {
        let mut sinks = std::mem::take(&mut self.sinks);
        for sink in sinks.iter_mut().filter(|sink| sink.failed.is_none()) {
            take_down(self.presenter.as_ref(), sink);
        }
        if let Some(presenter) = self.presenter.take() {
            presenter.stop();
        }
        self.device = None;
        self.notices = None;
    }
}

impl Drop for WatchedVideo {
    fn drop(&mut self) {
        self.close();
    }
}

/// A sender for one sink's stage whose notices reach `notices` marked with `generation`, through a
/// thread of their own that ends once the stage has let go of its end.
fn forward_notices(generation: u64, notices: Sender<WatchNotice>) -> Result<Sender<DecodeNotice>, String> {
    let (told, heard) = mpsc::channel();
    std::thread::Builder::new()
        .name("pylon-media decode notices".into())
        .spawn(move || {
            for notice in heard {
                if notices.send(WatchNotice { generation, notice }).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| format!("no thread for a sink's notices: {error}"))?;
    Ok(told)
}

/// Stops a sink's pieces: no picture of it is handed out after this; its surfaces come back as
/// its stage ends, which it does on a thread of its own (a decode stuck in a driver must not hold
/// the caller).
fn take_down(presenter: Option<&Presenter>, sink: &mut Sink) {
    if let Some(presenter) = presenter {
        presenter.remove_sink(sink.id);
    }
    if let Some(stage) = sink.stage.take() {
        let spawned = std::thread::Builder::new().name("pylon-media decode stop".into()).spawn(move || stage.stop());
        if let Err(error) = spawned {
            tracing::error!(%error, "no thread to stop a decoder on");
        }
    }
}

/// Whether a stream of `codec` with `spatial_layers` is decoded as `decodes` says: whether
/// hardware may be tried, or why no decoder here takes it.
fn decodable(decodes: &DecodeProbe, codec: RecvCodec, spatial_layers: u8) -> Result<bool, String> {
    if !decodes.surfaces {
        return Err("no picture can be put into a surface here".into());
    }
    let layered = spatial_layers > 1;
    match decodes.decode.iter().find(|support| support.codec == codec) {
        Some(support) if layered && support.software => Ok(false),
        Some(support) if !layered && (support.hardware || support.software) => Ok(support.hardware),
        _ => Err(format!("{} is not decoded here", codec.name())),
    }
}

/// What a sink follows: a share its sound (same client and stream key), a webcam its owner's newest
/// microphone sink; else its own timing.
pub fn follow_of(kind: VideoKind, client: u64, stream_key: Option<&str>, audio: &[AudioView<'_>]) -> Follow {
    match kind {
        VideoKind::Stream => audio
            .iter()
            .find(|a| a.kind == AudioKind::StreamAudio && a.client == client && a.stream_key == stream_key)
            .map_or(Follow::Own, |a| Follow::Sound { audio: a.id }),
        VideoKind::Webcam => audio.iter().rev().find(|a| a.kind == AudioKind::Microphone && a.client == client).map_or(Follow::Own, |a| Follow::Voice { mic: a.id }),
    }
}

/// A stage's failure as a sink's, with its message.
fn decode_failure(failure: DecodeFailure) -> (SinkFailure, String) {
    match failure {
        DecodeFailure::Decoder(message) => (SinkFailure::Decoder, message),
        DecodeFailure::Stream(message) => (SinkFailure::Stream, message),
        DecodeFailure::Surfaces(message) => (SinkFailure::Surfaces, message),
        DecodeFailure::Internal(message) => (SinkFailure::Internal, message),
    }
}

/// The receive session's failure of a sink as a sink's.
fn receive_failure(reason: VideoSinkFailure) -> SinkFailure {
    match reason {
        VideoSinkFailure::Stream => SinkFailure::Stream,
        VideoSinkFailure::Internal => SinkFailure::Internal,
    }
}

/// `follows` and `follows_sink` of a row.
fn follows(follow: Follow) -> (&'static str, Option<SinkId>) {
    match follow {
        Follow::Own => ("own", None),
        Follow::Sound { audio } => ("sound", Some(audio)),
        Follow::Voice { mic } => ("voice", Some(mic)),
    }
}

/// A sink's row before anything is counted for it.
fn empty_row(sink: &Sink) -> WatchedRow {
    let (follows, follows_sink) = follows(sink.follow);
    WatchedRow {
        sink: sink.id,
        kind: sink.kind,
        client: sink.client,
        stream_key: sink.stream_key.clone(),
        codec: sink.codec,
        follows,
        follows_sink,
        decoder: sink.decoder.as_ref().map(|d| d.name.clone()),
        hardware: sink.decoder.as_ref().map(|d| d.hardware),
        failed: None,
        width: None,
        height: None,
        packets: 0,
        bytes: 0,
        bitrate_bps: 0,
        packets_lost: 0,
        loss_fraction: None,
        nacks: 0,
        plis: 0,
        key_frames: 0,
        decrypt_drops: DecryptDrops::default(),
        frames_received: 0,
        frames_decoded: 0,
        frames_presented: 0,
        frames_dropped: FramesDropped::default(),
        received_fps: 0.0,
        decoded_fps: 0.0,
        presented_fps: 0.0,
        jitter_ms: 0.0,
        buffer_delay_ms: None,
        decode_ms_median: None,
        decode_ms_max: None,
        sync_offset_ms: None,
        surfaces_held: 0,
    }
}

/// A live sink's row: the receiving, the decoding and the presenting joined.
fn live_row(sink: &mut Sink, receive: Option<&VideoSinkStats>, present: Option<&PresentStats>) -> WatchedRow {
    let mut row = empty_row(sink);
    if let Some(stats) = receive {
        row.packets = stats.packets;
        row.bytes = stats.bytes;
        row.packets_lost = stats.packets_lost;
        row.loss_fraction = stats.loss_fraction;
        row.nacks = stats.nacks;
        row.plis = stats.plis;
        row.key_frames = stats.key_frames;
        row.decrypt_drops = stats.decrypt_drops;
        row.frames_received = stats.frames_received;
        row.frames_dropped.incomplete = stats.frames_dropped_incomplete;
        row.frames_dropped.behind = stats.frames_dropped_behind;
        row.received_fps = sink.rates.received_fps;
        row.bitrate_bps = sink.rates.bitrate_bps;
    }
    if let Some(stage) = sink.stage.as_mut() {
        let decoded = stage.stats();
        let now = Instant::now();
        if let Some((at, before)) = sink.decoded {
            let seconds = now.saturating_duration_since(at).as_secs_f64();
            if seconds > 0.0 {
                row.decoded_fps = decoded.frames_decoded.saturating_sub(before) as f64 / seconds;
            }
        }
        sink.decoded = Some((now, decoded.frames_decoded));
        row.frames_decoded = decoded.frames_decoded;
        row.frames_dropped.decode = decoded.frames_dropped_decode;
        row.frames_dropped.no_surface = decoded.frames_dropped_no_surface;
        // Pictures the presenter's queue had no room for are late, as those it dropped itself.
        row.frames_dropped.late = decoded.frames_dropped_late;
        row.decode_ms_median = decoded.decode_ms_median;
        row.decode_ms_max = decoded.decode_ms_max;
        row.surfaces_held = decoded.surfaces_held;
    }
    if let Some(stats) = present {
        row.frames_presented = stats.frames_presented;
        row.frames_dropped.late += stats.frames_dropped_late;
        row.presented_fps = stats.presented_fps;
        row.jitter_ms = stats.jitter_ms;
        row.buffer_delay_ms = stats.buffer_delay_ms;
        row.sync_offset_ms = stats.sync_offset_ms;
        row.width = stats.width;
        row.height = stats.height;
    }
    row
}

/// A live sink's row as it is removed (see `WatchedVideo::remove`).
fn last_row(sink: &mut Sink, receive: Option<&VideoSinkStats>, present: Option<&PresentStats>) -> WatchedRow {
    let Some(receive) = receive else {
        if let Some(last) = &sink.last {
            return last.clone();
        }
        return live_row(sink, None, present);
    };
    let mut row = live_row(sink, Some(receive), present);
    if let Some(last) = &sink.last {
        row.received_fps = last.received_fps;
        row.bitrate_bps = last.bitrate_bps;
        row.decoded_fps = last.decoded_fps;
        row.presented_fps = last.presented_fps;
        row.jitter_ms = last.jitter_ms;
        row.buffer_delay_ms = last.buffer_delay_ms;
        row.decode_ms_median = last.decode_ms_median;
        row.decode_ms_max = last.decode_ms_max;
        row.sync_offset_ms = last.sync_offset_ms;
    }
    row
}

/// A failed sink's row: its counters as they last were, its rates and times gone.
fn failed_row(sink: &Sink, reason: SinkFailure) -> WatchedRow {
    let mut row = sink.last.clone().unwrap_or_else(|| empty_row(sink));
    row.failed = Some(reason);
    row.decoder = sink.decoder.as_ref().map(|d| d.name.clone());
    row.hardware = sink.decoder.as_ref().map(|d| d.hardware);
    row.bitrate_bps = 0;
    row.received_fps = 0.0;
    row.decoded_fps = 0.0;
    row.presented_fps = 0.0;
    row.buffer_delay_ms = None;
    row.decode_ms_median = None;
    row.decode_ms_max = None;
    row.sync_offset_ms = None;
    row.surfaces_held = 0;
    row
}
