// A call's received pictures in the voice process (PROTOCOL.md, `add_video_sink` and "The frame
// channel"): each video sink is the receive session's sink of it, whose pictures go to a
// `DecodeStage` of its own, whose decoded pictures go to the call's one `Presenter`, which hands
// each out at its moment to the frame channel's output. What the stages tell (a decoder opened, a
// key frame wanted, a sink that cannot go on) comes into the main loop as `VideoInput`; the voice
// turns it into messages here.
//
// The call's GPU device is opened at its first video sink and shared by every sink's decoder; one
// that is lost is dropped, and the next video sink opens a new one (its sinks failed with it, and
// the host's own path has them). A sink that fails is taken down at once and stays failed, its
// counters as they last were, until the host removes it.

use std::{
    sync::mpsc::{self, Sender},
    time::Instant,
};

use pylon_media::{
    PlayedClocks, RecvCodec, RecvSession, RecvStats, SenderReports, SinkE2ee, SinkId, SourceBinding, VideoSinkFailure, VideoSinkParams, VideoSinkStats,
    video::{
        decode::{DecodeFailure, DecodeNotice, DecodePolicy, DecodeStage, DecoderInfo, GpuDevice, SurfaceLayout, TestFailure},
        present::{Follow, PresentStats, Presenter, SyncInputs},
    },
};

use crate::{
    Input,
    frames::{FrameChannel, FrameChannelOutput, GPU_DEADLINE, Named, SinkNames, within},
    voice::{VoiceInput, refusal},
    voice_protocol::{AddVideoSink, AudioKind, FailPart, Failed, FramesDropped, Message, VideoHello, VideoKind, VideoSinkOut},
};

/// What the process hands its pictures out with: what `hello.video` said, the frame channel, and
/// the clock of `t_ms`.
#[derive(Clone)]
pub struct Pictures {
    pub hello: VideoHello,
    pub channel: FrameChannel,
    pub epoch: Instant,
}

/// What a video sink's stage told, for the main loop.
pub struct VideoInput(DecodeNotice);

/// An audio sink as what pictures follow sees it.
#[derive(Clone)]
pub struct AudioView<'a> {
    pub id: SinkId,
    pub client: u64,
    pub kind: AudioKind,
    pub stream_key: Option<&'a str>,
}

/// `video_sink_failed`'s reason and message for a stage's failure.
fn decode_failure(failure: DecodeFailure) -> (&'static str, String) {
    match failure {
        DecodeFailure::Decoder(message) => ("decoder", message),
        DecodeFailure::Stream(message) => ("stream", message),
        DecodeFailure::Surfaces(message) => ("surfaces", message),
        DecodeFailure::Internal(message) => ("internal", message),
    }
}

/// The same for the receive session's failure of a sink.
fn receive_failure(reason: VideoSinkFailure) -> &'static str {
    match reason {
        VideoSinkFailure::Stream => "stream",
        VideoSinkFailure::Internal => "internal",
    }
}

/// The figures of a sink's pictures as they came, between two of the receive session's reports.
#[derive(Default)]
struct Rates {
    /// The last report's time (the session's `ms_since_open`), pictures and bytes.
    last: Option<(u64, u64, u64)>,
    received_fps: f64,
    bitrate_bps: u64,
}

/// One video sink of the call.
pub struct VideoSink {
    pub sink: u32,
    pub id: SinkId,
    pub client: u64,
    pub kind: VideoKind,
    pub stream_key: Option<String>,
    codec: RecvCodec,
    stage: Option<DecodeStage>,
    pub follow: Follow,
    decoder: Option<DecoderInfo>,
    failed: Option<&'static str>,
    rates: Rates,
    /// The stage's pictures decoded when the stats were last said, and when.
    decoded: Option<(Instant, u64)>,
    /// The row last said; what a failed sink says from then on.
    last: Option<VideoSinkOut>,
}

/// A test-only opener for the call's GPU device.
#[cfg(test)]
pub type DeviceOpener = std::sync::Arc<dyn Fn() -> Result<GpuDevice, DecodeFailure> + Send + Sync>;

/// A call's pictures.
pub struct CallVideo {
    pictures: Pictures,
    sync: SyncInputs,
    names: SinkNames,
    presenter: Option<Presenter>,
    device: Option<GpuDevice>,
    /// Set once opening the call's GPU device timed out: every later `add_video_sink` of this call
    /// is refused at once with the same text, without starting another thread.
    device_timed_out: Option<String>,
    notices: Sender<DecodeNotice>,
    pub sinks: Vec<VideoSink>,
    #[cfg(test)]
    open_device: Option<DeviceOpener>,
}

impl CallVideo {
    /// A call's pictures, held to the sounds `played` tells by the capture times `reports` give.
    /// What the stages tell goes into `main`.
    pub fn new(pictures: Pictures, played: PlayedClocks, reports: SenderReports, main: Sender<Input>) -> CallVideo {
        let (notices, told) = mpsc::channel::<DecodeNotice>();
        let spawned = std::thread::Builder::new().name("pylon-media-host decode notices".into()).spawn(move || {
            for notice in told {
                if main.send(Input::Voice(VoiceInput::Video(VideoInput(notice)))).is_err() {
                    return;
                }
            }
        });
        if let Err(error) = spawned {
            tracing::error!(%error, "no thread for the decoders' notices");
        }
        CallVideo {
            pictures,
            sync: SyncInputs { played, reports },
            names: SinkNames::default(),
            presenter: None,
            device: None,
            device_timed_out: None,
            notices,
            sinks: Vec::new(),
            #[cfg(test)]
            open_device: None,
        }
    }

    #[cfg(test)]
    pub fn set_device_opener(&mut self, open: DeviceOpener) {
        self.open_device = Some(open);
    }

    pub fn has(&self, sink: u32) -> bool {
        self.sinks.iter().any(|video| video.sink == sink)
    }

    /// Whether a stream's picture follows the sound of audio sink `id`.
    pub fn holds(&self, id: SinkId) -> bool {
        if self.presenter.as_ref().is_some_and(Presenter::panicked) {
            return false;
        }
        self.sinks.iter().any(|video| video.failed.is_none() && video.follow == Follow::Sound { audio: id })
    }

    /// The call's GPU device: the one there is, unless unusable (lost or stuck); else a new one,
    /// opened within the GPU deadline. Once an open times out, the call remembers it and refuses
    /// later sinks at once.
    fn device(&mut self) -> Result<GpuDevice, String> {
        if let Some(message) = &self.device_timed_out {
            return Err(message.clone());
        }
        if self.device.as_ref().is_some_and(GpuDevice::unusable) {
            tracing::warn!("the GPU device is unusable (lost or stuck): a new one opens for the next sinks");
            self.device = None;
        }
        if let Some(device) = &self.device {
            return Ok(device.clone());
        }
        #[cfg(test)]
        let opened = match self.open_device.clone() {
            Some(open) => within(GPU_DEADLINE, "pylon-media-host gpu device", move || open()),
            None => within(GPU_DEADLINE, "pylon-media-host gpu device", || GpuDevice::open(SurfaceLayout::Linear)),
        };
        #[cfg(not(test))]
        let opened = within(GPU_DEADLINE, "pylon-media-host gpu device", || GpuDevice::open(SurfaceLayout::Linear));
        let Some(opened) = opened else {
            let message = format!("the GPU device did not open within {} s", GPU_DEADLINE.as_secs());
            self.device_timed_out = Some(message.clone());
            return Err(message);
        };
        let device = opened.map_err(|failure| decode_failure(failure).1)?;
        tracing::info!("GPU device open for the call's pictures");
        self.device = Some(device.clone());
        Ok(device)
    }

    fn presenter(&mut self) -> Result<&Presenter, String> {
        if self.presenter.as_ref().is_some_and(Presenter::panicked) {
            return Err("the presenter panicked".to_string());
        }
        if self.presenter.is_none() {
            let output = FrameChannelOutput::new(self.pictures.channel.clone(), self.names.clone());
            let presenter = Presenter::start(Box::new(output), self.sync.clone(), self.pictures.epoch).map_err(|e| e.to_string())?;
            self.presenter = Some(presenter);
        }
        self.presenter.as_ref().ok_or_else(|| "no presenter".to_string())
    }

    /// Adds a video sink to `recv` and starts its pieces, following `follow`; the refusal's text
    /// after `add_video_sink: ` otherwise, nothing added.
    pub fn add(&mut self, recv: &mut RecvSession, add: AddVideoSink, encrypted: bool, audio: &[AudioView<'_>]) -> Result<(), String> {
        let source = match add.kind {
            VideoKind::Webcam => SourceBinding { tag: 2, stream_key: None },
            VideoKind::Stream => SourceBinding { tag: 3, stream_key: add.stream_key.clone() },
        };
        let follow = follow_of(add.kind, add.client, add.stream_key.as_deref(), audio);
        let e2ee = encrypted.then_some(SinkE2ee { sender: add.client, source });
        let added = recv.add_video_sink(VideoSinkParams { rtp_parameters: add.rtp_parameters, e2ee }).map_err(|e| refusal(&e))?;
        let id = added.id;
        // Whether this sidecar decodes it, as `hello.video` said: a stream with spatial layers
        // only in software.
        let started = decodable(&self.pictures.hello, added.codec, added.spatial_layers).and_then(|hardware| self.start(id, added.codec, hardware, added.frames, add.sink, follow));
        let (stage, follow) = match started {
            Ok(started) => started,
            Err(message) => {
                if let Err(error) = recv.remove_sink(id) {
                    tracing::warn!(sink = add.sink, %error, "a refused video sink's receiving");
                }
                return Err(message);
            }
        };
        tracing::info!(sink = add.sink, client = add.client, kind = add.kind.name(), codec = added.codec.name(), spatial_layers = added.spatial_layers, ?follow, "video sink added");
        self.sinks.push(VideoSink {
            sink: add.sink,
            id,
            client: add.client,
            kind: add.kind,
            stream_key: add.stream_key,
            codec: added.codec,
            stage: Some(stage),
            follow,
            decoder: None,
            failed: None,
            rates: Rates::default(),
            decoded: None,
            last: None,
        });
        Ok(())
    }

    /// The device, the presenter's input and the stage of a sink being added.
    fn start(
        &mut self,
        id: SinkId,
        codec: RecvCodec,
        hardware: bool,
        frames: mpsc::Receiver<pylon_media::ReceivedFrame>,
        sink: u32,
        follow: Follow,
    ) -> Result<(DecodeStage, Follow), String> {
        let device = self.device()?;
        let notices = self.notices.clone();
        self.names.insert(id, Named::new(sink.into(), None));
        let pictures = self.presenter()?.add_sink(id, follow);
        match DecodeStage::start(id, codec, DecodePolicy { hardware }, device, frames, pictures, notices) {
            Ok(stage) => Ok((stage, follow)),
            Err(failure) => {
                if let Some(presenter) = &self.presenter {
                    presenter.remove_sink(id);
                }
                self.names.remove(id);
                self.pictures.channel.sink_removed(id);
                Err(decode_failure(failure).1)
            }
        }
    }

    /// Removes video sink `sink`; false when there is none.
    pub fn remove(&mut self, recv: &mut RecvSession, sink: u32) -> bool {
        let Some(at) = self.sinks.iter().position(|video| video.sink == sink) else {
            return false;
        };
        let mut video = self.sinks.remove(at);
        if video.failed.is_none() {
            self.take_down(recv, &mut video);
        }
        tracing::info!(sink, "video sink removed");
        true
    }

    /// Stops a sink's pieces: no picture of it is handed out after this; its surfaces come back
    /// as its stage ends, which it does on a thread of its own (a decode stuck in a driver must
    /// not hold the line loop).
    fn take_down(&mut self, recv: &mut RecvSession, video: &mut VideoSink) {
        if let Some(presenter) = &self.presenter {
            presenter.remove_sink(video.id);
        }
        // Release names and leases directly by internal SinkId so a timed-out remove_sink never
        // leaks surfaces or affects a newly added sink that reuses the external u32 number.
        self.names.remove(video.id);
        self.pictures.channel.sink_removed(video.id);
        if let Err(error) = recv.remove_sink(video.id) {
            tracing::warn!(sink = video.sink, %error, "a video sink's receiving");
        }
        if let Some(stage) = video.stage.take() {
            let spawned = std::thread::Builder::new().name("pylon-media-host decode stop".into()).spawn(move || stage.stop());
            if let Err(error) = spawned {
                tracing::error!(%error, "no thread to stop a decoder on");
            }
        }
    }

    /// Fails sink `id` for `reason` once: its final counters are taken, its pieces go, and its
    /// row stays as it was. The message to say, or none for a sink failed already or not here.
    fn fail(&mut self, recv: &mut RecvSession, received: Option<&RecvStats>, id: SinkId, reason: &'static str, message: String) -> Option<Message> {
        let at = self.sinks.iter().position(|video| video.id == id && video.failed.is_none())?;
        let mut video = std::mem::replace(&mut self.sinks[at], placeholder());
        let present = self.presenter.as_ref().and_then(|presenter| presenter.sink_stats(video.id));
        let live_receive = recv.video_sink_stats(video.id);
        let receive = live_receive.as_ref().or_else(|| received.and_then(|stats| stats.video_sinks.iter().find(|row| row.sink == video.id)));
        let held = self.pictures.channel.held_of(video.id) as u32;
        let row = merge_row(&mut video, receive, present.as_ref(), held);
        video.last = Some(row);
        video.failed = Some(reason);
        self.take_down(recv, &mut video);
        let sink = video.sink;
        self.sinks[at] = video;
        if self.device.as_ref().is_some_and(GpuDevice::unusable) {
            tracing::warn!("the GPU device is unusable (lost or stuck): a new one opens for the next sinks");
            self.device = None;
        }
        tracing::warn!(sink, reason, %message, "video sink failed");
        Some(Message::VideoSinkFailed { sink, reason, message })
    }

    /// What a stage told: the message to say, if any.
    pub fn input(&mut self, recv: &mut RecvSession, received: Option<&RecvStats>, VideoInput(notice): VideoInput) -> Option<Message> {
        match notice {
            DecodeNotice::Opened { sink, decoder } => {
                let video = self.sinks.iter_mut().find(|video| video.id == sink && video.failed.is_none())?;
                tracing::info!(sink = video.sink, decoder = %decoder.name, hardware = decoder.hardware, "video sink decoding");
                video.decoder = Some(decoder.clone());
                Some(Message::VideoSinkOpened { sink: video.sink, codec: video.codec.name(), decoder: decoder.name, hardware: decoder.hardware })
            }
            DecodeNotice::KeyFrameWanted(sink) => {
                if self.sinks.iter().any(|video| video.id == sink && video.failed.is_none())
                    && let Err(error) = recv.request_key_frame(sink)
                {
                    tracing::debug!(sink = sink.0, %error, "a key frame for a decoder");
                }
                None
            }
            DecodeNotice::Failed { sink, failure } => {
                let (reason, message) = decode_failure(failure);
                self.fail(recv, received, sink, reason, message)
            }
        }
    }

    /// The receive session failed sink `id`: the message to say, if it is one of these.
    pub fn receive_failed(&mut self, recv: &mut RecvSession, received: Option<&RecvStats>, id: SinkId, reason: VideoSinkFailure, message: String) -> Option<Message> {
        self.fail(recv, received, id, receive_failure(reason), message)
    }

    /// What each sink follows, from the call's audio sinks now; the presenter told of each that
    /// changed.
    pub fn refollow(&mut self, audio: &[AudioView<'_>]) {
        for video in self.sinks.iter_mut().filter(|video| video.failed.is_none()) {
            let follow = follow_of(video.kind, video.client, video.stream_key.as_deref(), audio);
            if follow != video.follow {
                tracing::debug!(sink = video.sink, ?follow, "video sink follows");
                video.follow = follow;
                if let Some(presenter) = &self.presenter {
                    presenter.set_follow(video.id, follow);
                }
            }
        }
    }

    /// `test_fail_video`: makes a part of sink `sink` fail.
    pub fn test_fail(&self, sink: u64, part: FailPart) -> Result<(), String> {
        let video = self.sinks.iter().find(|video| u64::from(video.sink) == sink).ok_or_else(|| format!("sink {sink} is not a video sink"))?;
        let Some(stage) = &video.stage else {
            return Err(format!("sink {sink} has failed already"));
        };
        stage.test_fail(match part {
            FailPart::Hardware => TestFailure::Hardware,
            FailPart::Sink => TestFailure::Sink,
        });
        Ok(())
    }

    /// The receive session's report: the rates of each sink's pictures since its last one.
    pub fn received(&mut self, stats: &RecvStats) {
        for video in &mut self.sinks {
            let Some(row) = stats.video_sinks.iter().find(|row| row.sink == video.id) else {
                continue;
            };
            let now = (stats.ms_since_open, row.frames_received, row.bytes);
            if let Some((ms, frames, bytes)) = video.rates.last
                && now.0 > ms
            {
                let seconds = (now.0 - ms) as f64 / 1000.0;
                video.rates.received_fps = now.1.saturating_sub(frames) as f64 / seconds;
                video.rates.bitrate_bps = (now.2.saturating_sub(bytes) as f64 * 8.0 / seconds) as u64;
            }
            video.rates.last = Some(now);
        }
    }

    /// Every video sink's row of `stats`, in the order added, from the receive session's last
    /// report.
    pub fn rows(&mut self, received: Option<&RecvStats>) -> Vec<VideoSinkOut> {
        let presented = match &self.presenter {
            Some(presenter) if self.sinks.iter().any(|video| video.failed.is_none()) => presenter.stats(),
            _ => Vec::new(),
        };
        let channel = self.pictures.channel.clone();
        self.sinks
            .iter_mut()
            .map(|video| {
                if let Some(reason) = video.failed {
                    return failed_row(video, reason);
                }
                let receive = received.and_then(|stats| stats.video_sinks.iter().find(|row| row.sink == video.id));
                let present = presented.iter().find(|row| row.sink == video.id);
                let row = merge_row(video, receive, present, channel.held_of(video.id) as u32);
                video.last = Some(row.clone());
                row
            })
            .collect()
    }

    /// Checks whether the presenter panicked and fails any live sinks.
    pub fn check_presenter(&mut self, recv: &mut RecvSession, received: Option<&RecvStats>) -> Vec<Message> {
        if !self.presenter.as_ref().is_some_and(Presenter::panicked) {
            return Vec::new();
        }
        let ids: Vec<SinkId> = self.sinks.iter().filter(|video| video.failed.is_none()).map(|video| video.id).collect();
        ids.into_iter()
            .filter_map(|id| self.fail(recv, received, id, "internal", "the presenter panicked".into()))
            .collect()
    }

    /// Stops every sink's pieces and the presenter.
    pub fn close(&mut self, recv: &mut RecvSession) {
        let mut sinks = std::mem::take(&mut self.sinks);
        for video in sinks.iter_mut().filter(|video| video.failed.is_none()) {
            self.take_down(recv, video);
        }
        if let Some(presenter) = self.presenter.take() {
            presenter.stop();
        }
    }
}

/// Whether this sidecar decodes a stream of `codec` with `spatial_layers`, as `hello.video` said:
/// whether hardware may be tried (one spatial layer, and the GPU decodes the codec), or the
/// refusal's text when no decoder here can take it (a stream with spatial layers only in
/// software).
fn decodable(hello: &VideoHello, codec: RecvCodec, spatial_layers: u8) -> Result<bool, String> {
    let layered = spatial_layers > 1;
    match hello.codec(codec.name()) {
        Some(entry) if layered && entry.software => Ok(false),
        Some(entry) if !layered && (entry.hardware || entry.software) => Ok(entry.hardware),
        _ => Err(format!("{} is not decoded here", codec.name())),
    }
}

/// What a sink follows: a stream its sound (same client and stream key), a webcam its owner's
/// newest microphone sink; else its own timing.
fn follow_of(kind: VideoKind, client: u64, stream_key: Option<&str>, audio: &[AudioView<'_>]) -> Follow {
    match kind {
        VideoKind::Stream => audio
            .iter()
            .find(|a| a.kind == AudioKind::StreamAudio && a.client == client && a.stream_key == stream_key)
            .map_or(Follow::Own, |a| Follow::Sound { audio: a.id }),
        VideoKind::Webcam => audio.iter().rev().find(|a| a.kind == AudioKind::Microphone && a.client == client).map_or(Follow::Own, |a| Follow::Voice { mic: a.id }),
    }
}

/// A sink that is none, for the moment a failing one is taken out of the list.
fn placeholder() -> VideoSink {
    VideoSink {
        sink: 0,
        id: SinkId(0),
        client: 0,
        kind: VideoKind::Webcam,
        stream_key: None,
        codec: RecvCodec::H264,
        stage: None,
        follow: Follow::Own,
        decoder: None,
        failed: None,
        rates: Rates::default(),
        decoded: None,
        last: None,
    }
}

/// A sink's row before anything is counted for it.
fn empty_row(video: &VideoSink) -> VideoSinkOut {
    VideoSinkOut {
        sink: video.sink,
        client: video.client.to_string(),
        kind: video.kind.name(),
        stream_key: video.stream_key.clone(),
        codec: video.codec.name(),
        decoder: video.decoder.as_ref().map(|d| d.name.clone()),
        hardware: video.decoder.as_ref().map(|d| d.hardware),
        failed: Failed::No,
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
        decrypt_drops: Default::default(),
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

/// A live sink's row preserving prior presented/receive counters across empty or timed-out ticks.
fn merge_row(video: &mut VideoSink, receive: Option<&VideoSinkStats>, present: Option<&PresentStats>, held: u32) -> VideoSinkOut {
    let mut row = live_row(video, receive, present, held);
    if present.is_none()
        && let Some(prev) = &video.last
    {
        row.frames_presented = prev.frames_presented;
        row.width = prev.width;
        row.height = prev.height;
        row.jitter_ms = prev.jitter_ms;
    }
    if receive.is_none()
        && let Some(prev) = &video.last
    {
        row.packets = prev.packets;
        row.bytes = prev.bytes;
        row.packets_lost = prev.packets_lost;
        row.loss_fraction = prev.loss_fraction;
        row.nacks = prev.nacks;
        row.plis = prev.plis;
        row.key_frames = prev.key_frames;
        row.decrypt_drops = prev.decrypt_drops;
        row.frames_received = prev.frames_received;
        row.frames_dropped.incomplete = prev.frames_dropped.incomplete;
        row.frames_dropped.behind = prev.frames_dropped.behind;
    }
    row
}

/// A live sink's row: the receiving, the decoding and the presenting joined.
fn live_row(video: &mut VideoSink, receive: Option<&VideoSinkStats>, present: Option<&PresentStats>, held: u32) -> VideoSinkOut {
    let mut row = empty_row(video);
    row.surfaces_held = held;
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
        row.received_fps = video.rates.received_fps;
        row.bitrate_bps = video.rates.bitrate_bps;
    }
    if let Some(stage) = video.stage.as_mut() {
        let decoded = stage.stats();
        let now = Instant::now();
        if let Some((at, before)) = video.decoded {
            let seconds = now.saturating_duration_since(at).as_secs_f64();
            if seconds > 0.0 {
                row.decoded_fps = decoded.frames_decoded.saturating_sub(before) as f64 / seconds;
            }
        }
        video.decoded = Some((now, decoded.frames_decoded));
        row.frames_decoded = decoded.frames_decoded;
        row.frames_dropped.decode = decoded.frames_dropped_decode;
        row.frames_dropped.no_surface = decoded.frames_dropped_no_surface;
        // Pictures the presenter's queue had no room for are late, as those it dropped itself.
        row.frames_dropped.late = decoded.frames_dropped_late;
        row.decode_ms_median = decoded.decode_ms_median;
        row.decode_ms_max = decoded.decode_ms_max;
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

/// A failed sink's row: its counters as they last were, its rates and times gone.
fn failed_row(video: &VideoSink, reason: &'static str) -> VideoSinkOut {
    let mut row = video.last.clone().unwrap_or_else(|| empty_row(video));
    row.failed = Failed::Reason(reason);
    row.decoder = video.decoder.as_ref().map(|d| d.name.clone());
    row.hardware = video.decoder.as_ref().map(|d| d.hardware);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn video(kind: VideoKind, client: u64, stream_key: Option<&str>) -> VideoSink {
        let mut video = placeholder();
        video.kind = kind;
        video.client = client;
        video.stream_key = stream_key.map(str::to_owned);
        video
    }

    fn audio(id: u64, client: u64, kind: AudioKind, stream_key: Option<&str>) -> AudioView<'_> {
        AudioView { id: SinkId(id), client, kind, stream_key }
    }

    #[test]
    fn a_stream_follows_the_sound_of_its_own_client_and_stream_key_only() {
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
    fn a_webcam_follows_its_owners_newest_microphone_sink_and_never_a_streams_sound() {
        assert_eq!(follow_of(VideoKind::Webcam, 7, None, &[audio(1, 7, AudioKind::StreamAudio, Some("k"))]), Follow::Own);
        let mics = [audio(1, 7, AudioKind::Microphone, None), audio(2, 8, AudioKind::Microphone, None), audio(3, 7, AudioKind::Microphone, None), audio(4, 8, AudioKind::Microphone, None)];
        assert_eq!(follow_of(VideoKind::Webcam, 7, None, &mics), Follow::Voice { mic: SinkId(3) });
        assert_eq!(follow_of(VideoKind::Webcam, 7, None, &mics[..2]), Follow::Voice { mic: SinkId(1) });
    }

    #[test]
    fn a_codec_is_decoded_as_hello_said_and_spatial_layers_only_in_software() {
        use crate::voice_protocol::CodecDecode;
        let hello = VideoHello {
            decode: vec![
                CodecDecode { codec: "H264", hardware: true, software: true },
                CodecDecode { codec: "VP9", hardware: true, software: false },
                CodecDecode { codec: "AV1", hardware: false, software: true },
            ],
            surfaces: true,
        };
        assert_eq!(decodable(&hello, RecvCodec::H264, 1), Ok(true));
        assert_eq!(decodable(&hello, RecvCodec::Av1, 1), Ok(false));
        assert_eq!(decodable(&hello, RecvCodec::Vp9, 1), Ok(true));
        // VP9 in layers needs software, which this one lacks.
        assert_eq!(decodable(&hello, RecvCodec::Vp9, 3), Err("VP9 is not decoded here".into()));
        assert_eq!(decodable(&hello, RecvCodec::H264High, 1), Err("H264High is not decoded here".into()));
        assert_eq!(decodable(&VideoHello::unanswered(), RecvCodec::H264, 1), Ok(false));
    }

    /// A call's pictures with no presenter yet, and sinks put in as if added.
    fn call_video(sinks: Vec<VideoSink>) -> CallVideo {
        let (main, _) = mpsc::channel();
        let pictures = Pictures { hello: VideoHello::unanswered(), channel: FrameChannel::new(), epoch: Instant::now() };
        let mut video = CallVideo::new(pictures, PlayedClocks::new(4), SenderReports::default(), main);
        video.sinks = sinks;
        video
    }

    #[test]
    fn what_each_sink_follows_is_kept_right_as_audio_sinks_come_and_go() {
        let mut stream = video(VideoKind::Stream, 7, Some("7:1:screen"));
        stream.id = SinkId(10);
        let mut webcam = video(VideoKind::Webcam, 7, None);
        webcam.id = SinkId(11);
        let mut failed = video(VideoKind::Webcam, 7, None);
        failed.id = SinkId(12);
        failed.failed = Some("decoder");
        let mut call = call_video(vec![stream, webcam, failed]);
        let follows = |call: &CallVideo| call.sinks.iter().map(|v| v.follow).collect::<Vec<_>>();

        let mut audio = vec![audio(1, 7, AudioKind::Microphone, None)];
        call.refollow(&audio);
        assert_eq!(follows(&call), [Follow::Own, Follow::Voice { mic: SinkId(1) }, Follow::Own]);
        // The stream's sound comes: the stream is held to it, and holds it.
        audio.push(audio_of(2, AudioKind::StreamAudio, Some("7:1:screen")));
        call.refollow(&audio);
        assert_eq!(follows(&call)[0], Follow::Sound { audio: SinkId(2) });
        assert!(call.holds(SinkId(2)) && !call.holds(SinkId(1)));
        // The owner's microphone replaced (Hi-Fi on): the newer one.
        audio.push(audio_of(3, AudioKind::Microphone, None));
        call.refollow(&audio);
        assert_eq!(follows(&call)[1], Follow::Voice { mic: SinkId(3) });
        audio.retain(|a| a.id != SinkId(1));
        call.refollow(&audio);
        assert_eq!(follows(&call)[1], Follow::Voice { mic: SinkId(3) });
        // Both go: each on its own timing again; a failed sink is never told.
        audio.clear();
        call.refollow(&audio);
        assert_eq!(follows(&call), [Follow::Own, Follow::Own, Follow::Own]);
        assert!(!call.holds(SinkId(2)));
    }

    fn audio_of(id: u64, kind: AudioKind, stream_key: Option<&'static str>) -> AudioView<'static> {
        AudioView { id: SinkId(id), client: 7, kind, stream_key }
    }

    #[test]
    fn each_failure_maps_to_the_documents_reason() {
        assert_eq!(decode_failure(DecodeFailure::Decoder("x".into())), ("decoder", "x".into()));
        assert_eq!(decode_failure(DecodeFailure::Stream("s".into())), ("stream", "s".into()));
        assert_eq!(decode_failure(DecodeFailure::Surfaces("y".into())), ("surfaces", "y".into()));
        assert_eq!(decode_failure(DecodeFailure::Internal("z".into())), ("internal", "z".into()));
        assert_eq!(receive_failure(VideoSinkFailure::Stream), "stream");
        assert_eq!(receive_failure(VideoSinkFailure::Internal), "internal");
    }

    #[test]
    fn a_failed_sinks_row_keeps_its_counters_says_its_reason_and_drops_its_rates() {
        let mut sink = video(VideoKind::Stream, 7, Some("k"));
        sink.sink = 57;
        sink.decoder = Some(DecoderInfo { name: "h264 (vaapi)".into(), hardware: true });
        let mut last = empty_row(&sink);
        last.frames_received = 600;
        last.frames_presented = 590;
        last.presented_fps = 60.0;
        last.surfaces_held = 3;
        last.sync_offset_ms = Some(2.0);
        sink.last = Some(last);
        let row = failed_row(&sink, "decoder");
        assert_eq!((row.frames_received, row.frames_presented), (600, 590));
        assert_eq!((row.presented_fps, row.surfaces_held, row.sync_offset_ms), (0.0, 0, None));
        assert_eq!(serde_json::to_value(&row).unwrap()["failed"], "decoder");
        assert_eq!(serde_json::to_value(empty_row(&sink)).unwrap()["failed"], false);
        assert_eq!(row.decoder.as_deref(), Some("h264 (vaapi)"));
    }

    #[test]
    fn call_video_preserves_last_stats_across_empty_or_timed_out_ticks() {
        let mut sink = video(VideoKind::Stream, 7, Some("k"));
        sink.sink = 1;
        sink.id = SinkId(10);
        let mut last = empty_row(&sink);
        last.packets = 123;
        last.frames_received = 60;
        last.frames_presented = 58;
        last.width = Some(1920);
        last.height = Some(1080);
        last.jitter_ms = 3.5;
        sink.last = Some(last);
        let mut call = call_video(vec![sink]);
        let rows = call.rows(None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].frames_presented, 58, "last frames_presented must survive empty/timed-out tick");
        assert_eq!((rows[0].width, rows[0].height), (Some(1920), Some(1080)));
        assert_eq!(rows[0].jitter_ms, 3.5);
        assert_eq!(rows[0].packets, 123);
        assert_eq!(rows[0].frames_received, 60);
        // Second consecutive empty tick must still preserve them.
        let rows2 = call.rows(None);
        assert_eq!(rows2[0].frames_presented, 58);
        assert_eq!(rows2[0].width, Some(1920));
    }

    #[test]
    fn call_video_device_replaces_stuck_gpu_device() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let mut call = call_video(Vec::new());
        call.set_device_opener(std::sync::Arc::new(move || {
            calls_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(GpuDevice::software_only())
        }));
        let first = call.device().unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        first.mark_stuck();
        let _second = call.device().unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2, "stuck GPU device must be reopened");
    }

    #[test]
    fn call_video_take_down_removes_old_sink_name_without_touching_reused_external_number() {
        let (main, _) = mpsc::channel();
        let channel = FrameChannel::new();
        let pictures = Pictures { hello: VideoHello::unanswered(), channel, epoch: Instant::now() };
        let mut call = CallVideo::new(pictures, PlayedClocks::new(4), SenderReports::default(), main);
        call.names.insert(SinkId(10), Named::new(1, None));
        call.names.insert(SinkId(11), Named::new(1, None));

        let mut old = video(VideoKind::Stream, 7, Some("k"));
        old.sink = 1;
        old.id = SinkId(10);
        let caps = serde_json::from_str(include_str!("../../pylon-media/testdata/router_rtp_capabilities_opus.json")).unwrap();
        let transport = serde_json::from_str(include_str!("../../pylon-media/testdata/transport.json")).unwrap();
        let (mut recv, _, _, _) = RecvSession::open(pylon_media::RecvParams {
            router_rtp_capabilities: caps,
            transport,
            e2ee: false,
            video: false,
        })
        .unwrap();
        call.take_down(&mut recv, &mut old);
        assert!(call.names.get(SinkId(10)).is_none(), "old SinkId name must be removed directly in take_down");
        assert!(call.names.get(SinkId(11)).is_some(), "new SinkId sharing external u32 number must stay registered");
    }

    #[test]
    fn call_video_fails_live_sinks_when_presenter_panicked() {
        use pylon_media::{
            video::{
                decode::{ColorDescription, DecodedFrame, UploadPool, Nv12Picture},
                present::{FrameOutput, PresentedFrame},
            },
        };
        struct PanicOutput;
        impl FrameOutput<DecodedFrame> for PanicOutput {
            fn present(&mut self, _frame: PresentedFrame) {
                panic!("simulated presenter output panic");
            }
            fn sink_removed(&mut self, _sink: SinkId) {}
        }
        let sync = SyncInputs { played: PlayedClocks::new(4), reports: SenderReports::default() };
        let presenter = Presenter::start(Box::new(PanicOutput), sync, Instant::now()).unwrap();
        let tx = presenter.add_sink(SinkId(10), Follow::Own);
        let pool = UploadPool::new(&GpuDevice::software_only(), 16, 16, 1).unwrap();
        let surface = pool.upload(&Nv12Picture::new(16, 16).unwrap()).unwrap().unwrap();
        let frame = DecodedFrame {
            sink: SinkId(10),
            surface,
            width: 16,
            height: 16,
            visible: pylon_media::video::decode::Rect { x: 0, y: 0, width: 16, height: 16 },
            color: ColorDescription { primaries: 1, transfer: 1, matrix: 1, full_range: false },
            key: true,
            rtp_time: 0,
            capture_time: None,
            arrival: Instant::now(),
            decoded: Instant::now(),
            decode_time: std::time::Duration::ZERO,
        };
        let _ = tx.try_send(frame);
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while !presenter.panicked() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(presenter.panicked());

        let mut sink = video(VideoKind::Stream, 7, Some("k"));
        sink.sink = 42;
        sink.id = SinkId(10);
        let mut call = call_video(vec![sink]);
        call.presenter = Some(presenter);

        let caps = serde_json::from_str(include_str!("../../pylon-media/testdata/router_rtp_capabilities_opus.json")).unwrap();
        let transport = serde_json::from_str(include_str!("../../pylon-media/testdata/transport.json")).unwrap();
        let (mut recv, _, _, _) = RecvSession::open(pylon_media::RecvParams {
            router_rtp_capabilities: caps,
            transport,
            e2ee: false,
            video: false,
        })
        .unwrap();
        let msgs = call.check_presenter(&mut recv, None);
        assert_eq!(msgs.len(), 1);
        assert!(matches!(&msgs[0], Message::VideoSinkFailed { sink: 42, reason: "internal", .. }));
        assert_eq!(call.sinks[0].failed, Some("internal"));
        assert!(call.presenter().is_err());
    }
}
