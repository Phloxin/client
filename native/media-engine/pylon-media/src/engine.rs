// One sending session: str0m in RTP mode through the direct API on a transport thread of its
// own, fed by a `Source` on a second thread and, with audio, an `AudioSource` on a third. Opened in
// a call it may send the video as two simulcast layers: every frame of both, and the audio, goes
// through the one `Encryption` on the transport thread, the only place that counts.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_e2ee::{Codec, Encryptor, FrameError};
use serde::Serialize;
use serde_json::Value;
use str0m::{
    Event as RtcEvent, Input, Output, Rtc,
    bwe::{Bitrate, BweKind},
    change::DirectApi,
    format::{Codec as RtpCodec, CodecConfig, FormatParams},
    ice::IceCreds,
    media::{Frequency, KeyframeRequestKind, MediaKind, Mid, Rid},
    net::Transmit,
    rtp::{Extension, ExtensionMap, ExtensionSerializer, ExtensionValues, RtpWrite, SeqNo, Ssrc},
    stats::MediaEgressStats,
};

use crate::{
    AudioParams, E2eeParams, Error, IceRestartOutcome, KEY_LEN, OpenParams, Opened, RouteLost, SourceBinding, VideoCodec,
    audio::{AudioControl, AudioSource, EncodedAudioFrame, SAMPLE_RATE, audio_frame_channel},
    av1::{self, DEPENDENCY_DESCRIPTOR_URI, DependencyDescriptor},
    h264::{self, PAYLOAD_LIMIT},
    link::{self, Link, RouteWatch},
    params,
    restart::{self, Restarts},
    source::{EncodedFrame, LayerSplit, Source, SourceControl, SourceReport, frame_channel},
    wire::{self, AUDIO_MID, AudioWire, Format, LAYERS, MID, RemoteTransport, Wire},
};

/// The Dependency Descriptor of one packet, as `RtpWrite::ext_vals` carries it to the
/// serializer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DependencyDescriptorBytes(Vec<u8>);

/// Writes the engine's own Dependency Descriptor into the RTP header (AV1 only).
#[derive(Debug)]
struct DependencyDescriptorSerializer;

impl ExtensionSerializer for DependencyDescriptorSerializer {
    fn write_to(&self, buf: &mut [u8], ev: &ExtensionValues) -> usize {
        match ev.user_values.get::<DependencyDescriptorBytes>() {
            Some(DependencyDescriptorBytes(bytes)) if bytes.len() <= buf.len() => {
                buf[..bytes.len()].copy_from_slice(bytes);
                bytes.len()
            }
            _ => 0,
        }
    }

    // Only sent, never read.
    fn parse_value(&self, _buf: &[u8], _ev: &mut ExtensionValues) -> bool {
        false
    }

    fn is_video(&self) -> bool {
        true
    }

    fn is_audio(&self) -> bool {
        false
    }

    // Three or nine bytes, so the one-byte form always does.
    fn requires_two_byte_form(&self, ev: &ExtensionValues) -> bool {
        ev.user_values.get::<DependencyDescriptorBytes>().is_some_and(|d| d.0.len() > 16)
    }
}

/// Frames that wait between the source and the transport thread before pushes fail.
const FRAME_QUEUE: usize = 8;
/// Audio packets that wait between the audio source and the transport thread before pushes fail:
/// 80 ms of 20 ms packets at most.
const AUDIO_FRAME_QUEUE: usize = 4;
/// What one audio packet carries besides its Opus payload: about 55 bytes of RTP header and
/// extensions, SRTP tag and frame encryption trailer, and 28 of UDP and IPv4 headers.
const AUDIO_PACKET_OVERHEAD_BYTES: u64 = 83;
/// The minimum passed to the bandwidth estimator. Zero, so str0m pads only its own floor of
/// 50 kbps (`PADDING_TARGET` in its pacer) when there is nothing to send.
const MIN_BITRATE: Bitrate = Bitrate::ZERO;
pub(crate) const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// What the video may send and may look for, in bits per second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bounds {
    /// The most it may send now.
    cap: u64,
    /// The most it is ever to send, whatever the link has room for.
    limit: u64,
    /// Nothing else in the call sends video.
    alone: bool,
}

impl Bounds {
    /// One maximum for all: what may be sent is what there is to look for.
    fn at(max: u64) -> Self {
        Bounds { cap: max, limit: max, alone: false }
    }

    /// What the estimator is to look for. The cap of an only sender is made from its own estimate:
    /// held to that, the estimator would never see more asked for than it already has, and would not
    /// probe. Beside another sender the cap says what may be taken from it, and paused the uplink is
    /// the others'.
    fn ceiling(&self, paused: bool) -> u64 {
        if self.alone && !paused { self.cap.max(self.limit) } else { self.cap }
    }
}

/// The minimum passed to the estimator for a share whose source asked to sustain `sustain` toward a
/// larger picture: that, never over the share's maximum; zero when nothing is asked.
fn minimum(sustain: u64, max: u64) -> Bitrate {
    if sustain == 0 { MIN_BITRATE } else { Bitrate::bps(sustain.min(max)) }
}

/// What the source asks the transport to sustain, as last handed to str0m.
#[derive(Debug, Default)]
struct Sustain {
    asked: u64,
}

impl Sustain {
    /// The minimum to hand to str0m when `asked` changed, `None` when it is as before.
    fn changed(&mut self, asked: u64, max: u64) -> Option<Bitrate> {
        if asked == self.asked {
            return None;
        }
        self.asked = asked;
        Some(minimum(asked, max))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IceState {
    New,
    Checking,
    Connected,
    Completed,
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyFrameKind {
    Pli,
    Fir,
}

/// Why an engine stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// `close` was called or the `Engine` was dropped.
    Requested,
    /// The transport is gone (str0m stopped).
    Disconnected,
    /// A fatal error, reported just before.
    Error,
}

/// The engine's counters, once a second after connecting.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Stats {
    /// The codec of the stream being sent, as `hello.codecs` names it.
    pub codec: &'static str,
    pub ms_since_open: u64,
    pub frames_sent: u64,
    pub key_frames_sent: u64,
    pub frames_dropped_source: u64,
    pub frames_dropped_encryption: u64,
    pub media_packets_sent: u64,
    pub media_bytes_sent: u64,
    pub rtx_packets_sent: u64,
    /// Bytes of those on the socket, retransmissions and padding: str0m does not count
    /// its padding on its own.
    pub rtx_bytes_sent: u64,
    /// The rate str0m is asked to sustain with media and padding, 0 for none.
    pub sustain_bitrate_bps: u64,
    /// Packets in str0m's send queue (media, resends, padding), from `StreamTx::queue_info`.
    pub queued_packets: u64,
    /// The highest `queued_packets` since the last statistics.
    pub queued_packets_max: u64,
    /// Bytes in the same queue now, and the highest since the last statistics.
    pub queued_bytes: u64,
    pub queued_bytes_max: u64,
    /// The highest queue since the last statistics in milliseconds of the target bitrate.
    pub queued_ms_max: u64,
    pub bandwidth_estimate_bps: Option<u64>,
    pub target_bitrate_bps: u64,
    /// Frames the source did not encode because the queue was too deep.
    pub frames_skipped_backlog: u64,
    /// Frames the source did not encode because the frame rate gave way, and the current N
    /// (one frame in N encoded).
    pub frames_skipped_rate: u64,
    pub frame_rate_divisor: Option<u32>,
    /// The size the encoder runs at now, `None` for sources without an encoder or before it
    /// opened, and the steps of that size down and up on a tight link, in all.
    pub encoded_width: Option<u32>,
    pub encoded_height: Option<u32>,
    pub size_steps_down: u64,
    pub size_steps_up: u64,
    /// The encoder's configured bitrate and what it produced over the last second.
    pub encoder_bitrate_bps: Option<u64>,
    pub encoder_output_bps: Option<u64>,
    /// Encode time per frame since the last statistics.
    pub encode_ms_median: Option<f64>,
    pub encode_ms_max: Option<f64>,
    /// Key frames the source made because one was asked for.
    pub key_frames_forced: u64,
    /// Key frames made from the kept frame because nothing new came.
    pub key_frames_repeated: u64,
    /// A screen capture's counters, `None` for other sources: frames the compositor
    /// delivered, frames handed to the encoder, frames a newer one replaced, the buffer path
    /// (`dmabuf` or `memory`), and the delay from a frame arriving to the encoder taking it
    /// since the last statistics.
    pub capture_frames_delivered: Option<u64>,
    pub capture_frames_taken: Option<u64>,
    pub capture_frames_dropped_rate: Option<u64>,
    pub capture_buffer_path: Option<&'static str>,
    pub capture_delay_ms_median: Option<f64>,
    pub capture_delay_ms_max: Option<f64>,
    /// The time between frames sent by their capture times since the last statistics (the
    /// timeline a viewer plays back), `None` with fewer than two.
    pub frame_interval_ms_median: Option<f64>,
    pub frame_interval_ms_p95: Option<f64>,
    pub frame_interval_ms_max: Option<f64>,
    /// Of those intervals, ones over 1.5 times the producer's interval times the divisor in
    /// force, in all.
    pub frame_gaps_long: u64,
    /// The time between frames handed to str0m since the last statistics, `None` with fewer
    /// than two.
    pub send_interval_ms_p95: Option<f64>,
    pub send_interval_ms_max: Option<f64>,
    /// Frames the capture timed by their arrival because the compositor gave no usable time,
    /// `None` for sources that do not capture.
    pub capture_frames_untimed: Option<u64>,
    pub rtt_ms: Option<f64>,
    pub loss_fraction: Option<f32>,
    pub nacks: u64,
    pub plis: u64,
    pub firs: u64,
    pub dtls_version: Option<String>,
    /// The audio's counters while it is on, from an open with audio until the audio ends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioStats>,
    /// The encoder's name, whether it runs on the GPU, and how many simulcast layers are encoded,
    /// `None` for a source that does not say. For a host in the same process: never serialized,
    /// so the statistics a sidecar sends stay as they are.
    #[serde(skip)]
    pub encoder: Option<&'static str>,
    #[serde(skip)]
    pub hardware: Option<bool>,
    #[serde(skip)]
    pub layers: Option<u8>,
}

/// The audio's counters, in all unless said otherwise.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AudioStats {
    pub frames_sent: u64,
    /// Of those, frames whose every sample was zero: the target was quiet, or rendered nothing and
    /// the framer filled the time in.
    pub silence_frames_sent: u64,
    /// Frames the source made while the transport was too far behind to take them.
    pub frames_dropped_capture: u64,
    /// Frames not encoded because they were finished too long after their capture.
    pub frames_dropped_stale: u64,
    pub frames_dropped_encryption: u64,
    pub packets_sent: u64,
    pub bytes_sent: u64,
    /// The audio's packets on the socket since the last statistics.
    pub bitrate_bps: u64,
    /// From capture to the encoder, and the encode time, per frame since the last statistics.
    pub capture_delay_ms_median: Option<f64>,
    pub encode_ms_median: Option<f64>,
}

/// What an engine reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    IceState(IceState),
    Connected,
    KeyFrameRequest(KeyFrameKind),
    Stats(Stats),
    Error { message: String, fatal: bool },
    /// The encoder did not open for the stream's codec before its first frame. Not fatal: the
    /// transport and the source go on, nothing is sent until `set_codec`.
    EncoderFailed { codec: VideoCodec, message: String },
    /// The audio could not start or stopped (its source failed or ended). Not fatal: its media is
    /// gone from the transport, the video goes on.
    AudioFailed { message: String },
    Closed(CloseReason),
    /// News only an engine opened for a call (`open_in_call`) gives.
    Call(CallNews),
}

/// What an engine inside a call tells its call besides the events every engine has.
#[derive(Clone, Debug, PartialEq)]
pub enum CallNews {
    /// An ICE restart ended.
    IceRestart(IceRestartOutcome),
    /// The OS says there is no route to the node.
    RouteLost(RouteLost),
    /// The video source failed. The transport and the stream stay, another source may be put in
    /// its place.
    SourceFailed { message: String },
}

/// How many simulcast layers an engine sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layers {
    One,
    Two,
}

/// What each of two layers may send, in bits per second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerCaps {
    pub small_bps: u64,
    /// `None` sheds the large layer: the source stops encoding it.
    pub large_bps: Option<u64>,
    /// What the estimator is to sustain with padding while the large layer is shed.
    pub seek_bps: u64,
}

impl LayerCaps {
    fn check(&self) -> Result<(), Error> {
        params::check_bitrate(self.small_bps)?;
        if let Some(large) = self.large_bps {
            params::check_bitrate(large)?;
        }
        params::check_bitrate(self.total())?;
        if self.seek_bps > 0 {
            params::check_bitrate(self.seek_bps)?;
        }
        Ok(())
    }

    /// What both layers may send together.
    fn total(&self) -> u64 {
        self.small_bps.saturating_add(self.large_bps.unwrap_or(0))
    }

    /// The caps a video of at most `max` starts with: the small layer's ceiling first, the large
    /// one the rest, shed when there is none.
    fn within(max: u64) -> Self {
        let small_bps = max.min(LAYERS[0].1);
        LayerCaps { small_bps, large_bps: Some(max - small_bps).filter(|rest| *rest > 0), seek_bps: 0 }
    }
}

/// Opens an engine inside a call, as `Engine::open` does and with these differences: it finds a
/// dead path within some 4 s, can restart ICE on it, and gives `Event::Call`; a source that fails
/// or ends does not end it, another may be put in its place; and with `Layers::Two` it sends the
/// video as two simulcast layers (the router's Baseline H264, `EncodedFrame::layer` 0 and 1), both
/// sealed with the one key and the one counter.
pub fn open_in_call(params: OpenParams, layers: Layers) -> Result<(Engine, Opened, Receiver<Event>), Error> {
    // A call's media is never sent in the clear: without the frame key there is nothing to open.
    if params.e2ee.is_none() {
        return Err(Error::InvalidState("an engine in a call is opened with frame encryption"));
    }
    if layers == Layers::Two && params.video.codec != VideoCodec::H264 {
        return Err(Error::invalid(format!("two layers are sent in H264 alone, not {}", params.video.codec.name())));
    }
    Engine::open_with(params, Some(layers))
}

/// One encoded frame for the sharer's own preview, in the clear. It is the sharer's
/// screen: no `Debug`, never logged.
pub struct PreviewFrame {
    pub codec: VideoCodec,
    pub key: bool,
    /// The frame's capture time since the engine opened.
    pub t_ms: f64,
    pub data: Vec<u8>,
}

/// Takes the stream preview's frames on the transport thread. It must never wait:
/// false when it did not take the frame, which is then dropped for the preview only.
pub type PreviewTap = Box<dyn FnMut(PreviewFrame) -> bool + Send>;

/// After a frame the stream preview's tap did not take, a key frame is asked for at most this
/// often.
const PREVIEW_ASK_SPACING: Duration = Duration::from_secs(5);

/// The stream preview's gate: nothing is handed over before a key frame, and after
/// a frame the tap did not take, nothing until the next key frame.
struct StreamPreview {
    tap: PreviewTap,
    waiting_for_key: bool,
    /// When a frame the tap did not take last asked for a key frame.
    asked: Option<Instant>,
}

impl StreamPreview {
    /// Turned on: it waits for a key frame, and asks the source for one at once.
    fn on(tap: PreviewTap, control: &SourceControl) -> Self {
        control.want_key_frame();
        StreamPreview { tap, waiting_for_key: true, asked: None }
    }

    fn wants(&self, key: bool) -> bool {
        key || !self.waiting_for_key
    }

    /// Hands a wanted frame over at `now`. One the tap did not take asks for a key frame, at
    /// most once every `PREVIEW_ASK_SPACING`, under the source's 500 ms spacing.
    fn hand(&mut self, frame: PreviewFrame, control: &SourceControl, now: Instant) {
        let taken = (self.tap)(frame);
        self.waiting_for_key = !taken;
        if !taken && self.asked.is_none_or(|at| now.saturating_duration_since(at) >= PREVIEW_ASK_SPACING) {
            self.asked = Some(now);
            control.want_key_frame();
        }
    }
}

/// The RTP timestamps of one stream, from the frames' capture times.
#[derive(Debug)]
struct RtpClock {
    base: u32,
    first: Option<Instant>,
    /// 90 kHz ticks since `first` of the timestamp handed out last.
    last: Option<u128>,
}

impl RtpClock {
    fn new(base: u32) -> Self {
        RtpClock { base, first: None, last: None }
    }

    /// The RTP timestamp of a frame captured at `capture`: never one that is not after the last
    /// (a second line of defence behind the pipeline's rule).
    fn at(&mut self, capture: Instant) -> u32 {
        let first = *self.first.get_or_insert(capture);
        let nanos = capture.saturating_duration_since(first).as_nanos();
        let mut ticks = (nanos * 90_000 + 500_000_000) / 1_000_000_000;
        if let Some(last) = self.last
            && ticks <= last
        {
            ticks = last + 1;
        }
        self.last = Some(ticks);
        self.base.wrapping_add(ticks as u32)
    }
}

/// The RTP timestamps of the audio (48 kHz): each frame steps by the samples of the one before,
/// so the receiver sees no jitter in them, whatever the capture clock's drift; the drift goes into
/// the sender reports through each packet's wallclock. The first frame of a new timeline, and the
/// first after frames were dropped, steps by the capture time since the frame sent before it
/// instead, and is marked, as is the very first.
#[derive(Debug)]
pub(crate) struct AudioRtpClock {
    next: u32,
    /// The timestamp, capture time and samples of the frame sent last.
    last: Option<(u32, Instant, u32)>,
    /// Frames were dropped since the frame sent last.
    resync: bool,
}

impl AudioRtpClock {
    pub(crate) fn new(base: u32) -> Self {
        AudioRtpClock { next: base, last: None, resync: false }
    }

    /// A frame after the last sent was dropped.
    pub(crate) fn dropped(&mut self) {
        self.resync = true;
    }

    /// The RTP timestamp and the marker bit of the next frame sent.
    pub(crate) fn stamp(&mut self, capture: Instant, samples: u32, discontinuity: bool) -> (u32, bool) {
        let (timestamp, marker) = match self.last {
            None => (self.next, true),
            Some((last, last_capture, last_samples)) if discontinuity || self.resync => {
                let elapsed = capture.saturating_duration_since(last_capture).as_nanos();
                let ticks = (elapsed * u128::from(SAMPLE_RATE) + 500_000_000) / 1_000_000_000;
                // Never back into the frame before.
                let step = (ticks as u64).max(u64::from(last_samples));
                (last.wrapping_add(step as u32), true)
            }
            Some(_) => (self.next, false),
        };
        self.last = Some((timestamp, capture, samples));
        self.next = timestamp.wrapping_add(samples);
        self.resync = false;
        (timestamp, marker)
    }
}

/// Frame encryption: one encryptor, so one key and one counter for the video and the audio, and
/// the binding of each.
pub(crate) struct Encryption {
    encryptor: Encryptor,
    video: pylon_e2ee::Source,
    /// Stream audio with the video's stream key, while the audio is on.
    pub(crate) audio: Option<pylon_e2ee::Source>,
}

impl Encryption {
    /// The video's encryption as `e2ee` sets it, without audio.
    pub(crate) fn new(e2ee: &E2eeParams) -> Result<Self, Error> {
        let format = params::format(e2ee.format)?;
        let video = e2ee.source.to_source()?;
        let mut encryptor = Encryptor::new(e2ee.kid, e2ee.counter);
        encryptor.set_key(format, e2ee.epoch, &e2ee.key);
        Ok(Encryption { encryptor, video, audio: None })
    }

    fn seal_video(&mut self, codec: Codec, frame: &[u8]) -> Result<Vec<u8>, FrameError> {
        self.encryptor.encrypt(codec, &self.video, frame)
    }

    /// `None` without an audio binding: nothing is sent in the clear.
    pub(crate) fn seal_audio(&mut self, packet: &[u8]) -> Option<Result<Vec<u8>, FrameError>> {
        let binding = self.audio.as_ref()?;
        Some(self.encryptor.encrypt(Codec::Opus, binding, packet))
    }
}

/// The audio's place on the transport, from what the open asked for: the router's Opus and the
/// binding the audio is sealed with, made from the video's. An error is the `audio_error` of the
/// open.
fn open_audio(caps: &Value, video: &Wire, asked: AudioParams, bound: Option<&SourceBinding>) -> Result<(AudioWire, Option<pylon_e2ee::Source>), Error> {
    asked.check()?;
    let audio = AudioWire::from_router_capabilities(caps, asked.bitrate, asked.ptime_ms)?;
    audio.check_extensions(video)?;
    let binding = bound.map(SourceBinding::to_stream_audio).transpose()?;
    Ok((audio, binding))
}

/// What the audio takes of the estimate while it is on: its bitrate and its packets' overhead at
/// its packet rate (twice the packets with 10 ms frames as with 20 ms).
fn audio_reserve(audio: Option<&AudioWire>) -> u64 {
    audio.map_or(0, |audio| {
        let packets_per_second = 1000 / u64::from(audio.ptime_ms.max(1));
        u64::from(audio.bitrate) + AUDIO_PACKET_OVERHEAD_BYTES * 8 * packets_per_second
    })
}

/// What str0m's estimator is handed. The minimum to sustain: what the source asked (never over the
/// video's maximum) and, while the audio is on, the audio's reserve on top, since the audio's
/// packets count toward what is sustained while the video's target leaves its reserve out; zero
/// when nothing is asked. The rate it may grow to: the video's maximum and the audio's reserve on
/// top, so the audio does not lower the video's ceiling. The minimum never exceeds it.
fn estimator_bitrates(sustain: u64, max: u64, audio: Option<&AudioWire>) -> (Bitrate, Bitrate) {
    let reserve = audio_reserve(audio);
    let floor = if sustain == 0 { MIN_BITRATE } else { Bitrate::bps(sustain.min(max) + reserve) };
    (floor, Bitrate::bps(max + reserve))
}

enum Command {
    Start(Box<dyn Source>),
    /// The audio's source, started once connected.
    StartAudio(Box<dyn AudioSource>),
    SetKey(pylon_e2ee::Format, u8, [u8; KEY_LEN]),
    SetMaxBitrate(Bounds),
    DropMedia(u64),
    /// Fails the audio as its source would, with the message.
    FailAudio(String),
    /// The stream preview on (with its tap) or off.
    StreamPreview(Option<PreviewTap>),
    /// Ends the stream and declares the next in the wire's codec, answering its RTP parameters.
    SetCodec(Wire, Numbers, Sender<Value>),
    /// The host's source for the new stream exists: its frames may go.
    StartStream,
    RestartIce(IceCreds, Duration),
    SetPaused(bool),
    RequestKeyFrame,
    ReplaceSource(Box<dyn Source>),
    /// Declares audio beside the video, answering its RTP parameters.
    AddAudio(AudioWire, Option<pylon_e2ee::Source>, Sender<Result<Value, Error>>),
    EndAudio,
    SetLayers(LayerCaps),
    /// Takes the small layer away, answering the RTP parameters of the large one alone.
    SingleLayer(Sender<Value>),
    Close,
}

/// The threads of sources another one took the place of. The transport thread puts them here and
/// never waits for them: one stuck in a driver holds up nothing but the close, which joins them.
type Replaced = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// One sending session.
pub struct Engine {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
    encrypted: bool,
    started: bool,
    /// The layers of an engine opened in a call, `None` outside one.
    in_call: Option<Layers>,
    /// Whether the open or `add_audio` gave the audio RTP parameters, and whether its source was
    /// given.
    audio: AtomicBool,
    audio_started: AtomicBool,
    /// What audio added later must fit and be bound by: the video's header extension ids, the same
    /// for every codec of the router, and its binding, `None` in the clear.
    wire: Wire,
    binding: Option<SourceBinding>,
    replaced: Replaced,
    /// What a codec change takes its payload types and extensions from, and the payload types
    /// str0m was built with.
    router_rtp_capabilities: Value,
    payload_types: Vec<u8>,
}

fn random_u32() -> Result<u32, Error> {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).map_err(|e| Error::Io(format!("random: {e}")))?;
    Ok(u32::from_be_bytes(bytes))
}

/// The session's CNAME: 20 random letters and digits. Every RTP parameters the engine hands out
/// carry it, video after a codec change and audio alike, so the node keeps one capture clock
/// estimate for all of them. str0m's own SDES CNAMEs differ; mediasoup reads only the signalled one.
pub(crate) fn session_cname() -> Result<String, Error> {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).map_err(|e| Error::Io(format!("random: {e}")))?;
    Ok(bytes.iter().map(|b| CHARS[*b as usize % CHARS.len()] as char).collect())
}

/// SSRCs, first sequence number and timestamp base for one stream.
pub(crate) struct Numbers {
    pub(crate) ssrc: u32,
    rtx_ssrc: u32,
    pub(crate) seq: u64,
    pub(crate) rtp_base: u32,
}

impl Numbers {
    /// Numbers whose SSRCs are none of `taken`.
    fn pick_beside(taken: &[u32]) -> Result<Self, Error> {
        loop {
            let numbers = Self::pick()?;
            if ![numbers.ssrc, numbers.rtx_ssrc].iter().any(|ssrc| taken.contains(ssrc)) {
                return Ok(numbers);
            }
        }
    }

    pub(crate) fn pick() -> Result<Self, Error> {
        let nonzero = || loop {
            match random_u32() {
                Ok(0) => continue,
                other => break other,
            }
        };
        let ssrc = nonzero()?;
        let rtx_ssrc = loop {
            let candidate = nonzero()?;
            if candidate != ssrc {
                break candidate;
            }
        };
        Ok(Numbers {
            ssrc,
            rtx_ssrc,
            // Never 0: mediasoup takes a first sequence number of 0 as a wrap.
            seq: (random_u32()? % 32767) as u64 + 1,
            rtp_base: random_u32()?,
        })
    }
}

/// One encoding of the video being sent, on an SSRC of its own: the only one, or one of two
/// simulcast layers. It has no key and no counter: every frame of every layer is sealed by the
/// transport's one `Encryption`.
struct Layer {
    /// Its number in the source's frames (`EncodedFrame::layer`).
    number: u8,
    /// Its rid, by which str0m tells two streams on one mid apart; `None` for an only encoding.
    rid: Option<&'static str>,
    ssrc: Ssrc,
    rtx_ssrc: Ssrc,
    seq: u64,
    rtp_clock: RtpClock,
    /// Frames before it were not sent, so none is until a key frame.
    waiting_for_key: bool,
    /// NACKs, PLIs, FIRs and the loss in its last egress report.
    reported: (u64, u64, u64, Option<f32>),
}

impl Layer {
    fn new(number: u8, rid: Option<&'static str>, numbers: &Numbers) -> Self {
        Layer {
            number,
            rid,
            ssrc: Ssrc::from(numbers.ssrc),
            rtx_ssrc: Ssrc::from(numbers.rtx_ssrc),
            seq: numbers.seq,
            rtp_clock: RtpClock::new(numbers.rtp_base),
            waiting_for_key: false,
            reported: (0, 0, 0, None),
        }
    }

    /// The video's only encoding, as every engine with one layer sends it.
    fn only(numbers: &Numbers) -> Self {
        Self::new(0, None, numbers)
    }
}

/// Declares the video media on `mid` and a stream for each of `layers`.
fn declare_video(api: &mut DirectApi<'_>, mid: Mid, layers: &[Layer]) {
    api.declare_media(mid, MediaKind::Video);
    for layer in layers {
        api.declare_stream_tx(layer.ssrc, Some(layer.rtx_ssrc), mid, layer.rid.map(Into::into));
    }
}

/// The RTP parameters of the video on `mid` as `layers` send it.
fn video_rtp_parameters(wire: &Wire, mid: &str, layers: &[Layer], cname: &str) -> Value {
    match layers {
        [Layer { rid: None, ssrc, rtx_ssrc, .. }] => wire.rtp_parameters(mid, **ssrc, **rtx_ssrc, cname),
        _ => {
            let encodings = layers.iter().filter_map(|layer| Some((layer.rid?, *layer.ssrc, *layer.rtx_ssrc)));
            wire.layered_rtp_parameters(mid, encodings, cname)
        }
    }
}

/// Declares audio on `mid`. It is unpaced in str0m: its packets go ahead of the video's queue.
fn declare_audio(api: &mut DirectApi<'_>, mid: Mid, numbers: &Numbers) {
    api.declare_media(mid, MediaKind::Audio);
    api.declare_stream_tx(Ssrc::from(numbers.ssrc), None, mid, None);
}

/// Registers `wire`'s codec and its RTX with str0m.
pub(crate) fn add_codec(config: &mut CodecConfig, wire: &Wire) {
    match wire.format {
        Format::H264 { profile_level_id } => {
            config.add_h264(wire.pt.into(), Some(wire.rtx_pt.into()), true, profile_level_id);
        }
        // The general entry with the router's parameters.
        Format::Av1 { profile, level_idx, tier, .. } => config.add_config(
            wire.pt.into(),
            Some(wire.rtx_pt.into()),
            RtpCodec::Av1,
            Frequency::NINETY_KHZ,
            None,
            FormatParams {
                profile: Some(profile),
                level_idx: Some(level_idx),
                tier: Some(tier),
                ..Default::default()
            },
        ),
    }
}

/// Registers the router's Opus with str0m: its clock rate times the sender reports.
pub(crate) fn add_opus(config: &mut CodecConfig, pt: u8) {
    let format = FormatParams { stereo: Some(true), use_inband_fec: Some(true), use_dtx: Some(false), ..Default::default() };
    config.add_config(pt.into(), None, RtpCodec::Opus, Frequency::FORTY_EIGHT_KHZ, Some(2), format);
}

impl Engine {
    /// Binds the socket and starts ICE and DTLS toward the node's transport.
    pub fn open(params: OpenParams) -> Result<(Engine, Opened, Receiver<Event>), Error> {
        Self::open_with(params, None)
    }

    /// `open`, or with `in_call` `open_in_call` with those layers.
    fn open_with(params: OpenParams, in_call: Option<Layers>) -> Result<(Engine, Opened, Receiver<Event>), Error> {
        let opened_at = Instant::now();
        let wire = Wire::from_router_capabilities(&params.router_rtp_capabilities, params.video.codec)?;
        let remote = RemoteTransport::from_json(&params.transport)?;
        params.video.check()?;
        let mut encryption = params.e2ee.as_ref().map(Encryption::new).transpose()?;
        let layers = if in_call == Some(Layers::Two) {
            let small = Numbers::pick()?;
            let large = Numbers::pick_beside(&[small.ssrc, small.rtx_ssrc])?;
            vec![Layer::new(0, Some(LAYERS[0].0), &small), Layer::new(1, Some(LAYERS[1].0), &large)]
        } else {
            vec![Layer::only(&Numbers::pick()?)]
        };
        let ssrcs: Vec<u32> = layers.iter().flat_map(|layer| [*layer.ssrc, *layer.rtx_ssrc]).collect();
        let binding = params.e2ee.as_ref().map(|e2ee| e2ee.source.clone());
        let cname = session_cname()?;
        // The audio asked for, if `open` can tell at once that it can be sent. Otherwise why not:
        // the video opens without it.
        let (audio, audio_error) = match params.audio.map(|asked| open_audio(&params.router_rtp_capabilities, &wire, asked, binding.as_ref())) {
            None => (None, None),
            Some(Ok((audio, binding))) => {
                if let Some(encryption) = &mut encryption {
                    encryption.audio = binding;
                }
                (Some((audio, Numbers::pick_beside(&ssrcs)?)), None)
            }
            Some(Err(error)) => {
                let message = match error {
                    Error::InvalidParameters(message) => message,
                    other => other.to_string(),
                };
                tracing::warn!(%message, "no audio, the video opens without it");
                (None, Some(message))
            }
        };

        let link = Link::open(remote.candidate)?;

        let start = Bitrate::bps(params.video.start_bitrate);
        let max = Bitrate::bps(params.video.max_bitrate);

        // str0m takes its codecs only when it is built, so the router's other video codecs are
        // there too for a codec change later. The session's own goes first: str0m pads and probes
        // with the first one before media flows.
        let wires: Vec<Wire> = std::iter::once(wire.clone())
            .chain(
                [VideoCodec::H264, VideoCodec::H264High, VideoCodec::Av1]
                    .into_iter()
                    .filter(|codec| *codec != wire.codec)
                    .filter_map(|codec| Wire::from_router_capabilities(&params.router_rtp_capabilities, codec).ok()),
            )
            .collect();
        let mut exts = ExtensionMap::empty();
        exts.set(wire.mid_id, Extension::RtpMid);
        exts.set(wire.abs_send_time_id, Extension::AbsoluteSendTime);
        exts.set(wire.twcc_id, Extension::TransportSequenceNumber);
        // Written only on frames that carry a descriptor, the AV1 ones.
        if let Some(dependency_descriptor_id) = wires.iter().find_map(|wire| match wire.format {
            Format::Av1 { dependency_descriptor_id, .. } => Some(dependency_descriptor_id),
            Format::H264 { .. } => None,
        }) {
            exts.set(dependency_descriptor_id, Extension::with_serializer(DEPENDENCY_DESCRIPTOR_URI, DependencyDescriptorSerializer));
        }
        // Which layer a packet is of, beside its SSRC, as a browser's simulcast says it.
        if in_call == Some(Layers::Two) {
            for (id, extension) in [(wire.rid_id, Extension::RtpStreamId), (wire.repaired_rid_id, Extension::RepairedRtpStreamId)] {
                if let Some(id) = id {
                    exts.set(id, extension);
                }
            }
        }
        let mut config = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_rtp_mode(true)
            .clear_codecs()
            .set_extension_map(exts)
            .enable_bwe(Some(start))
            .set_stats_interval(Some(STATS_INTERVAL));
        if in_call.is_some() {
            restart::voice_ice_timing(&mut config);
        }
        for wire in &wires {
            add_codec(config.codec_config(), wire);
        }
        // In a call the router's Opus is there from the start, for audio added later.
        let opus = audio.as_ref().map(|(audio, _)| audio.pt).or_else(|| in_call.and_then(|_| wire::opus_payload_type(&params.router_rtp_capabilities)));
        if let Some(pt) = opus {
            add_opus(config.codec_config(), pt);
        }
        let payload_types = wires.iter().map(|wire| wire.pt).collect();
        let mut rtc = config.build(Instant::now());
        link.add_candidates(&mut rtc);

        let dtls_parameters = {
            let mut api = rtc.direct_api();
            let dtls_parameters = link::connect(&mut api, &remote)?;
            declare_video(&mut api, MID.into(), &layers);
            if let Some((_, audio_numbers)) = &audio {
                declare_audio(&mut api, AUDIO_MID.into(), audio_numbers);
            }
            dtls_parameters
        };
        let (floor, ceiling) = estimator_bitrates(0, max.as_u64(), audio.as_ref().map(|(audio, _)| audio));
        rtc.bwe().set_bitrate(floor, ceiling);

        let opened = Opened {
            dtls_parameters,
            rtp_parameters: video_rtp_parameters(&wire, MID, &layers, &cname),
            audio_rtp_parameters: audio.as_ref().map(|(audio, numbers)| audio.rtp_parameters(numbers.ssrc, &cname)),
            audio_error,
        };

        if let Some((audio, audio_numbers)) = &audio {
            tracing::info!(pt = audio.pt, ssrc = audio_numbers.ssrc, first_seq = audio_numbers.seq, bitrate = audio.bitrate, ptime_ms = audio.ptime_ms, "audio open");
        }
        let encrypted = encryption.is_some();
        tracing::info!(
            local = %link.local,
            remote = %remote.candidate,
            pt = wire.pt,
            rtx_pt = wire.rtx_pt,
            ssrc = *layers[0].ssrc,
            rtx_ssrc = *layers[0].rtx_ssrc,
            first_seq = layers[0].seq,
            encrypted,
            start_bps = start.as_u64(),
            max_bps = max.as_u64(),
            codec = wire.codec.name(),
            "engine open"
        );
        if let [_, large] = &layers[..] {
            tracing::info!(ssrc = *large.ssrc, rtx_ssrc = *large.rtx_ssrc, first_seq = large.seq, "large layer");
        }

        let (commands, command_rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let control = Arc::new(SourceControl::default());
        let reserve = audio_reserve(audio.as_ref().map(|(audio, _)| audio));
        control.set_target_bitrate(target(start.as_u64().saturating_sub(reserve), max.as_u64()));
        // The ladder steps up only to sizes the maximum carries.
        control.set_max_bitrate(max.as_u64(), max.as_u64());
        let caps = (in_call == Some(Layers::Two)).then(|| LayerCaps::within(max.as_u64()));
        control.set_layer_split(layer_split(caps, layers.len()));
        let opened_with_audio = audio.is_some();
        let audio = audio.map(|(wire, numbers)| AudioSend::new(AUDIO_MID.into(), wire, &numbers, opened_at));
        let replaced = Replaced::default();
        let opened_wire = wire.clone();
        let transport = Transport {
            rtc,
            link,
            in_call: in_call.is_some(),
            restarts: Restarts::default(),
            route: RouteWatch::default(),
            paused: false,
            cname,
            audios: u32::from(audio.is_some()),
            audio,
            ended_audio_threads: Vec::new(),
            wire,
            stream: 0,
            mid: MID.into(),
            waiting: None,
            stream_began: None,
            layers,
            caps,
            frame_number: 0,
            encryption,
            commands: command_rx,
            events,
            control,
            pending_source: None,
            source_thread: None,
            frames: None,
            source_dropped: Arc::new(AtomicU64::new(0)),
            replaced: replaced.clone(),
            replaced_report: SourceReport::default(),
            replaced_dropped: 0,
            opened_at,
            connected: false,
            next_stats: opened_at,
            drop_media: 0,
            start: start.as_u64(),
            bounds: Bounds::at(max.as_u64()),
            estimate: None,
            stats: Stats::default(),
            queue: QueueSample::default(),
            queue_max: QueueSample::default(),
            encrypt_errors_logged: Vec::new(),
            last_send: None,
            send_intervals: Vec::new(),
            stream_preview: None,
            preview_layer: 0,
            preview_layer_0_streak: 0,
            sustain: Sustain::default(),
        };
        let thread = std::thread::Builder::new()
            .name("pylon-media transport".into())
            .spawn(move || {
                let _priority = crate::priority::media_thread();
                transport.run()
            })
            .map_err(|e| Error::io("transport thread", e))?;

        Ok((
            Engine {
                commands,
                thread: Some(thread),
                encrypted,
                started: false,
                in_call,
                audio: AtomicBool::new(opened_with_audio),
                audio_started: AtomicBool::new(false),
                wire: opened_wire,
                binding,
                replaced,
                router_rtp_capabilities: params.router_rtp_capabilities,
                payload_types,
            },
            opened,
            event_rx,
        ))
    }

    /// Ends the stream being sent and makes the next one in `codec` on the same transport: the
    /// router's entry for it, new SSRCs, a mid of its own (the node takes it as a new source).
    /// Returns its RTP parameters for `CreateSource`. Its frames go once `start_stream` (or
    /// `start`, before the source was started) says the node has it; until then the source's
    /// frames are dropped. An error before anything changed when the router has no `codec`.
    pub fn set_codec(&self, codec: VideoCodec) -> Result<Value, Error> {
        self.one_layer("two layers keep their codec")?;
        let wire = Wire::from_router_capabilities(&self.router_rtp_capabilities, codec)?;
        if !self.payload_types.contains(&wire.pt) {
            return Err(Error::invalid(format!("payload type {} of {} was not there at open", wire.pt, codec.name())));
        }
        let numbers = Numbers::pick()?;
        let (reply, answer) = mpsc::channel();
        self.send(Command::SetCodec(wire, numbers, reply))?;
        answer.recv().map_err(|_| Error::Closed)
    }

    /// The node has the stream `set_codec` made: the source changes to its codec, and its frames
    /// go from the first one in it, a key frame.
    pub fn start_stream(&self) -> Result<(), Error> {
        self.send(Command::StartStream)
    }

    fn send(&self, command: Command) -> Result<(), Error> {
        self.commands.send(command).map_err(|_| Error::Closed)
    }

    /// Starts media from `source` once the transport is connected. Once per engine.
    pub fn start(&mut self, source: Box<dyn Source>) -> Result<(), Error> {
        if self.started {
            return Err(Error::InvalidState("already started"));
        }
        self.send(Command::Start(source))?;
        self.started = true;
        Ok(())
    }

    /// Starts the audio from `source` once the transport is connected. Once for each audio, and only
    /// when the open or `add_audio` gave audio RTP parameters. A source that cannot start or stops
    /// later ends the audio alone, with `Event::AudioFailed`.
    pub fn start_audio(&mut self, source: Box<dyn AudioSource>) -> Result<(), Error> {
        if !self.audio.load(Ordering::Relaxed) {
            return Err(Error::InvalidState("opened without audio"));
        }
        if self.audio_started.load(Ordering::Relaxed) {
            return Err(Error::InvalidState("audio already started"));
        }
        self.send(Command::StartAudio(source))?;
        self.audio_started.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Replaces the frame key, for the video and the audio alike. The kid and the counter carry on.
    pub fn set_key(&self, format: u8, epoch: u8, key: [u8; KEY_LEN]) -> Result<(), Error> {
        if !self.encrypted {
            return Err(Error::InvalidState("opened without E2EE, there is no key to replace"));
        }
        self.send(Command::SetKey(params::format(format)?, epoch, key))
    }

    /// Caps the target bitrate and what the estimator probes for. With two layers `set_layers` does.
    pub fn set_max_bitrate(&self, bps: u64) -> Result<(), Error> {
        self.one_layer("two layers are capped with set_layers")?;
        params::check_bitrate(bps)?;
        self.send(Command::SetMaxBitrate(Bounds::at(bps)))
    }

    /// Caps a share that is not to have the whole uplink: it may send `cap_bps` now, a part that
    /// moves with the link, and is never to send more than `limit_bps`, which does not. `alone` says
    /// that nothing else in the call sends video. With one layer, in a call only.
    pub fn set_share_cap(&self, cap_bps: u64, limit_bps: u64, alone: bool) -> Result<(), Error> {
        self.check_in_call()?;
        self.one_layer("two layers are capped with set_layers")?;
        params::check_bitrate(cap_bps)?;
        params::check_bitrate(limit_bps)?;
        self.send(Command::SetMaxBitrate(Bounds { cap: cap_bps, limit: limit_bps, alone }))
    }

    /// Test hook: drops the next `count` media packets on their way to the socket.
    pub fn drop_media_packets(&self, count: u64) -> Result<(), Error> {
        self.send(Command::DropMedia(count))
    }

    /// Test hook: fails the audio with `message` as its source failing would, whatever the source:
    /// `Event::AudioFailed`, its media gone, the video going on. Nothing when it has ended already.
    pub fn fail_audio(&self, message: impl Into<String>) -> Result<(), Error> {
        if !self.audio.load(Ordering::Relaxed) {
            return Err(Error::InvalidState("opened without audio"));
        }
        self.send(Command::FailAudio(message.into()))
    }

    /// Hands every frame sent from the next key frame on to `tap` in the clear, before
    /// encryption, or stops that with `None`. Turning it on, again too, asks the
    /// source for a key frame. Paused, the frames made go to `tap` alone. Of two layers it gets the
    /// large one's, the small one's while the large one is shed or none of it was made yet, from a
    /// key frame at each change.
    pub fn set_stream_preview(&self, tap: Option<PreviewTap>) -> Result<(), Error> {
        self.send(Command::StreamPreview(tap))
    }

    fn check_in_call(&self) -> Result<(), Error> {
        self.in_call.map(drop).ok_or(Error::InvalidState("not opened in a call"))
    }

    fn one_layer(&self, otherwise: &'static str) -> Result<(), Error> {
        if self.in_call == Some(Layers::Two) { Err(Error::InvalidState(otherwise)) } else { Ok(()) }
    }

    fn two_layers(&self) -> Result<(), Error> {
        if self.in_call == Some(Layers::Two) { Ok(()) } else { Err(Error::InvalidState("not opened with two layers")) }
    }

    /// Restarts ICE on the transport with the node's new `ice_parameters`, from its
    /// `IceRestarted` answer to `RestartIce`, for a path that died while the signalling lives.
    /// Sources, sealing and DTLS stay as they are: packets keep their SSRCs, sequence numbers and
    /// frame counters, and reach the node again once ICE connects. `CallNews::IceRestart` tells how
    /// it ended: connected; failed, when not connected `within`; or superseded by a newer restart.
    /// Harmless while the path is up. In a call only.
    pub fn restart_ice(&self, ice_parameters: &Value, within: Duration) -> Result<(), Error> {
        self.check_in_call()?;
        self.send(Command::RestartIce(restart::remote_credentials(ice_parameters)?, within))
    }

    /// Stops sending video and audio, or sends again. Paused, the sources go on and what they make
    /// is dropped before it is sealed; only padding and RTCP are sent. The command is taken between
    /// frames: after a pause returns at most one frame is still sealed, and what was sealed before
    /// still leaves the pacer's queue. Resumed, the source is asked for a key frame and the video
    /// goes on from it; sequence numbers and the counter go on where they were, the RTP timestamps
    /// step over the pause. In a call only.
    pub fn set_paused(&self, paused: bool) -> Result<(), Error> {
        self.check_in_call()?;
        self.send(Command::SetPaused(paused))
    }

    /// Asks the source for a key frame, of every layer, as a receiver's request does.
    pub fn request_key_frame(&self) -> Result<(), Error> {
        self.send(Command::RequestKeyFrame)
    }

    /// Puts `source` in the place of the started one, which is stopped, or which failed
    /// (`CallNews::SourceFailed`). The stream goes on: SSRCs, sequence numbers, timestamps, codec
    /// and counter, from the new source's first key frame. It is made for the stream's codec, or
    /// changes to it: it is asked to when there was a codec change. During one (before
    /// `start_stream`) nothing of it is sent until then. The old source's thread is not waited for
    /// before the engine closes. In a call only.
    pub fn replace_source(&self, source: Box<dyn Source>) -> Result<(), Error> {
        self.check_in_call()?;
        if !self.started {
            return Err(Error::InvalidState("not started"));
        }
        self.send(Command::ReplaceSource(source))
    }

    /// Declares the stream's audio on the running transport, when there is none: not asked for at
    /// the open, ended or failed. Each has an SSRC and a mid of its own (`a0`, `a1`, ...). Returns
    /// its RTP parameters for `CreateSource`; `start_audio` then gives its source. In a call only.
    pub fn add_audio(&self, params: AudioParams) -> Result<Value, Error> {
        self.check_in_call()?;
        let (audio, binding) = open_audio(&self.router_rtp_capabilities, &self.wire, params, self.binding.as_ref())?;
        let (reply, answer) = mpsc::channel();
        self.send(Command::AddAudio(audio, binding, reply))?;
        let rtp_parameters = answer.recv().map_err(|_| Error::Closed)??;
        self.audio.store(true, Ordering::Relaxed);
        self.audio_started.store(false, Ordering::Relaxed);
        Ok(rtp_parameters)
    }

    /// Ends the audio on purpose: its source is stopped, its media gone from the transport, without
    /// `Event::AudioFailed`. Nothing when there is none.
    pub fn end_audio(&self) -> Result<(), Error> {
        self.send(Command::EndAudio)?;
        self.audio.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// What each of two layers may send. Within it the engine follows its estimate, the small layer
    /// first. A large layer shed (`large_bps` `None`) is not sent whatever the source makes of it,
    /// and the estimator is asked to sustain `seek_bps` with padding, over the small layer's cap;
    /// back, it goes on from the key frame the source is asked for.
    pub fn set_layers(&self, caps: LayerCaps) -> Result<(), Error> {
        self.two_layers()?;
        caps.check()?;
        self.send(Command::SetLayers(caps))
    }

    /// Sends the large layer alone from now on, for a node that refuses two: its RTP parameters,
    /// the same but for the small layer's encoding. The source is asked for no small frames, and
    /// the caps of `set_layers` are one for their sum.
    pub fn single_layer(&self) -> Result<Value, Error> {
        self.two_layers()?;
        let (reply, answer) = mpsc::channel();
        self.send(Command::SingleLayer(reply))?;
        answer.recv().map_err(|_| Error::Closed)
    }

    /// Stops the engine and waits for its threads, those of replaced sources too: with a source
    /// that never returns it does not either.
    pub fn close(&mut self) {
        let _ = self.commands.send(Command::Close);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // The transport thread is gone: it puts none here any more.
        let replaced = std::mem::take(&mut *self.replaced.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        for thread in replaced {
            let _ = thread.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.close();
    }
}

/// The control loop of a real encoder: follow the estimate, stay under the cap.
fn target(estimate: u64, max: u64) -> u64 {
    (estimate.saturating_mul(9) / 10).min(max)
}

/// How a source divides the target between its layers: `caps` of an engine opened with two, of
/// which `sent` are sent.
fn layer_split(caps: Option<LayerCaps>, sent: usize) -> LayerSplit {
    match caps {
        None => LayerSplit::Only,
        Some(_) if sent == 1 => LayerSplit::LargeAlone,
        Some(caps) => LayerSplit::Both { small: caps.small_bps, large: caps.large_bps },
    }
}

/// The audio on the transport, from an open with audio or `add_audio` until the audio ends.
struct AudioSend {
    mid: Mid,
    wire: AudioWire,
    ssrc: Ssrc,
    seq: u64,
    clock: AudioRtpClock,
    control: Arc<AudioControl>,
    /// The source until the transport connects, then its thread and its packets.
    pending_source: Option<Box<dyn AudioSource>>,
    thread: Option<JoinHandle<()>>,
    frames: Option<Receiver<EncodedAudioFrame>>,
    /// Packets the source made that the queue had no room for.
    dropped: Arc<AtomicU64>,
    stats: AudioStats,
    /// When the statistics were last taken, and the bytes sent then.
    stats_at: (Instant, u64),
}

impl AudioSend {
    fn new(mid: Mid, wire: AudioWire, numbers: &Numbers, now: Instant) -> Self {
        let control = Arc::new(AudioControl::new(wire.bitrate, wire.ptime_ms));
        AudioSend {
            mid,
            wire,
            ssrc: Ssrc::from(numbers.ssrc),
            seq: numbers.seq,
            clock: AudioRtpClock::new(numbers.rtp_base),
            control,
            pending_source: None,
            thread: None,
            frames: None,
            dropped: Arc::new(AtomicU64::new(0)),
            stats: AudioStats::default(),
            stats_at: (now, 0),
        }
    }

    /// The counters since the last statistics, with the source's report taken out.
    fn take_stats(&mut self, now: Instant) -> AudioStats {
        let mut report = self.control.take_report();
        let mut stats = self.stats.clone();
        stats.frames_dropped_capture = self.dropped.load(Ordering::Relaxed);
        stats.frames_dropped_stale = report.frames_dropped_stale;
        let (at, bytes) = std::mem::replace(&mut self.stats_at, (now, stats.bytes_sent));
        let seconds = now.saturating_duration_since(at).as_secs_f64();
        if seconds > 0.0 {
            stats.bitrate_bps = ((stats.bytes_sent - bytes) as f64 * 8.0 / seconds).round() as u64;
        }
        stats.capture_delay_ms_median = median_max(&mut report.capture_delay_ms).0;
        stats.encode_ms_median = median_max(&mut report.encode_ms).0;
        stats
    }
}

/// A media's egress report. Video's counters come from the stream being sent only (not from an
/// ended one, nor from the audio); the audio's loss sets what its encoder protects against.
fn egress_stats(report: &MediaEgressStats, video_mid: Mid, audio: Option<&AudioControl>, stats: &mut Stats) {
    if report.mid == video_mid {
        stats.nacks = report.nacks;
        stats.plis = report.plis;
        stats.firs = report.firs;
        if let Some(loss) = report.loss {
            stats.loss_fraction = Some(loss);
        }
        if let Some(rtt) = report.rtt {
            stats.rtt_ms = Some(rtt.as_secs_f64() * 1000.0);
        }
    } else if wire::is_audio_mid(&report.mid)
        && let (Some(audio), Some(loss)) = (audio, report.loss)
    {
        audio.set_loss_fraction(loss);
    }
}

/// Everything the transport thread owns.
struct Transport {
    rtc: Rtc,
    link: Link,
    /// Opened in a call: the path is watched and may be restarted, `Event::Call` is given, and a
    /// source that fails does not end the engine.
    in_call: bool,
    restarts: Restarts,
    /// Whether the route to the node is known to be gone.
    route: RouteWatch,
    /// Nothing is sealed or sent.
    paused: bool,
    /// The session's CNAME, in every RTP parameters handed out.
    cname: String,
    audio: Option<AudioSend>,
    /// How many audios there were: the next one's mid.
    audios: u32,
    /// The threads of audio sources that ended, joined when the engine closes.
    ended_audio_threads: Vec<JoinHandle<()>>,
    /// The stream being sent: its codec, number (0, then one more for each codec change; the
    /// source's frames carry it) and mid.
    wire: Wire,
    stream: u64,
    mid: Mid,
    /// The codec of a stream `set_codec` made whose start has not come yet.
    waiting: Option<VideoCodec>,
    /// When the stream after a codec change was made, and the frames dropped since, until its
    /// first frame is sent.
    stream_began: Option<(Instant, u64)>,
    /// The stream's encodings, the lowest first: one, or with `caps` two.
    layers: Vec<Layer>,
    /// What each of two layers may send, `None` for an engine opened with one.
    caps: Option<LayerCaps>,
    /// The Dependency Descriptor's frame number: frames sent so far, wrapping (AV1).
    frame_number: u16,
    encryption: Option<Encryption>,
    commands: Receiver<Command>,
    events: Sender<Event>,
    control: Arc<SourceControl>,
    pending_source: Option<Box<dyn Source>>,
    source_thread: Option<JoinHandle<()>>,
    frames: Option<Receiver<EncodedFrame>>,
    source_dropped: Arc<AtomicU64>,
    replaced: Replaced,
    /// What the sources before the one now counted in all, and their frames dropped.
    replaced_report: SourceReport,
    replaced_dropped: u64,
    opened_at: Instant,
    connected: bool,
    next_stats: Instant,
    drop_media: u64,
    start: u64,
    bounds: Bounds,
    estimate: Option<u64>,
    stats: Stats,
    /// The send queue as last sampled, and the highest since the last statistics.
    queue: QueueSample,
    queue_max: QueueSample,
    encrypt_errors_logged: Vec<pylon_e2ee::FrameError>,
    /// When a frame was last handed to str0m, and the times between since the last statistics.
    last_send: Option<Instant>,
    send_intervals: Vec<f64>,
    /// The sharer's preview as the share itself, while it is on.
    stream_preview: Option<StreamPreview>,
    /// The layer the preview gets: the highest active one, falling back to layer 0 when the large
    /// layer is shed or suppressed.
    preview_layer: u8,
    /// Consecutive layer 0 frames seen while `preview_layer > 0` without an intervening frame of
    /// `preview_layer`.
    preview_layer_0_streak: u32,
    /// The rate to sustain with padding, as handed to str0m.
    sustain: Sustain,
}

/// One reading of str0m's send queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QueueSample {
    packets: u64,
    bytes: u64,
    /// `bytes` in milliseconds of the target bitrate.
    ms: u64,
}

impl QueueSample {
    fn max(self, other: QueueSample) -> QueueSample {
        QueueSample {
            packets: self.packets.max(other.packets),
            bytes: self.bytes.max(other.bytes),
            ms: self.ms.max(other.ms),
        }
    }
}

/// The source's next frame if one waits. A source whose end of the channel is gone has ended
/// (it returned or its thread panicked), and the engine has nothing left to send.
fn next_frame(frames: Option<&Receiver<EncodedFrame>>) -> Result<Option<EncodedFrame>, String> {
    match frames.map(Receiver::try_recv) {
        None | Some(Err(TryRecvError::Empty)) => Ok(None),
        Some(Ok(frame)) => Ok(Some(frame)),
        Some(Err(TryRecvError::Disconnected)) => Err("source: ended".into()),
    }
}

/// How long `bytes` take at `bps`, in milliseconds.
fn queue_ms(bytes: u64, bps: u64) -> u64 {
    if bps == 0 {
        return 0;
    }
    bytes.saturating_mul(8000) / bps
}

/// Milliseconds to three decimals, whole microseconds.
fn round_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

/// Median and largest of `values`.
pub(crate) fn median_max(values: &mut [f64]) -> (Option<f64>, Option<f64>) {
    if values.is_empty() {
        return (None, None);
    }
    values.sort_by(f64::total_cmp);
    (Some(round_ms(values[values.len() / 2])), Some(round_ms(values[values.len() - 1])))
}

/// Median, 95th percentile (nearest rank) and largest of `intervals`, `None` with fewer than
/// two.
fn interval_summary(intervals: &mut [f64]) -> Option<(f64, f64, f64)> {
    let n = intervals.len();
    if n < 2 {
        return None;
    }
    intervals.sort_by(f64::total_cmp);
    let p95 = intervals[(n * 95).div_ceil(100) - 1];
    Some((round_ms(intervals[n / 2]), round_ms(p95), round_ms(intervals[n - 1])))
}

impl Transport {
    fn run(mut self) {
        let reason = match self.run_loop() {
            Ok(reason) => reason,
            Err(message) => {
                tracing::error!(%message, "engine stopped");
                self.emit(Event::Error { message, fatal: true });
                CloseReason::Error
            }
        };
        self.control.stop();
        self.frames = None;
        if let Some(audio) = &mut self.audio {
            audio.control.stop();
            audio.frames = None;
        }
        if let Some(thread) = self.source_thread.take() {
            let _ = thread.join();
        }
        for thread in self.audio.as_mut().and_then(|audio| audio.thread.take()).into_iter().chain(self.ended_audio_threads.drain(..)) {
            let _ = thread.join();
        }
        tracing::info!(?reason, frames = self.stats.frames_sent, "engine closed");
        self.emit(Event::Closed(reason));
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn ms_since_open(&self) -> u64 {
        self.opened_at.elapsed().as_millis() as u64
    }

    fn run_loop(&mut self) -> Result<CloseReason, String> {
        let mut buffer = vec![0u8; 2000];
        loop {
            loop {
                match self.commands.try_recv() {
                    Ok(Command::Close) | Err(TryRecvError::Disconnected) => return Ok(CloseReason::Requested),
                    Ok(command) => self.command(command),
                    Err(TryRecvError::Empty) => break,
                }
            }
            if self.connected && self.pending_source.is_some()
                && let Err(message) = self.start_source()
            {
                self.source_failed(message.clone(), message)?;
            }
            if self.connected {
                self.start_audio_source();
            }

            let timeout = loop {
                match self.rtc.poll_output().map_err(|e| format!("poll_output: {e}"))? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(transmit) => self.transmit(transmit),
                    Output::Event(event) => self.rtc_event(event),
                }
            };

            if !self.rtc.is_alive() {
                return Ok(CloseReason::Disconnected);
            }
            if let Some(failure) = self.control.failure() {
                self.source_failed(format!("source: {failure}"), failure)?;
            }
            if let Some((stream, message)) = self.control.take_encoder_failure() {
                self.encoder_failed(stream, message);
            }
            if let Some(failure) = self.audio.as_ref().and_then(|audio| audio.control.failure()) {
                self.audio_failed(failure);
            }
            self.sample_queue();
            self.follow_sustain();

            let now = Instant::now();
            if let Some(outcome) = self.restarts.expired(now) {
                self.restart_ended(outcome);
            }
            if self.connected && now >= self.next_stats {
                self.emit_stats();
                self.next_stats = (self.next_stats + STATS_INTERVAL).max(now);
            }

            // Audio before video: its packets are small and must not wait behind a key frame.
            if let Some(frame) = self.next_audio_frame() {
                self.send_audio_frame(frame);
                continue;
            }

            match next_frame(self.frames.as_ref()) {
                Ok(Some(frame)) => {
                    self.send_frame(frame)?;
                    continue;
                }
                Ok(None) => {}
                // A source that failed just before it ended says why.
                Err(ended) => match self.control.failure() {
                    Some(failure) => self.source_failed(format!("source: {failure}"), failure)?,
                    None => self.source_failed(ended, "the source ended".into())?,
                },
            }

            if timeout <= now {
                self.rtc
                    .handle_input(Input::Timeout(now))
                    .map_err(|e| format!("handle_input timeout: {e}"))?;
                continue;
            }

            self.link.receive(&mut self.rtc, &mut buffer, timeout, now)?;
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            // A stream made before the source started is the one it starts with.
            Command::Start(source) => {
                self.pending_source = Some(source);
                self.start_stream();
            }
            Command::StartAudio(source) => match &mut self.audio {
                Some(audio) => audio.pending_source = Some(source),
                None => tracing::info!("the audio ended before its source was given"),
            },
            Command::SetCodec(wire, numbers, reply) => {
                let _ = reply.send(self.new_stream(wire, numbers));
            }
            Command::StartStream => self.start_stream(),
            Command::SetKey(format, epoch, key) => {
                if let Some(encryption) = &mut self.encryption {
                    encryption.encryptor.set_key(format, epoch, &key);
                    tracing::info!(epoch, "frame key replaced");
                }
            }
            Command::SetMaxBitrate(bounds) => {
                self.bounds = bounds;
                self.control.set_max_bitrate(bounds.limit, bounds.cap);
                self.hand_bitrates();
                self.update_target();
                // A call divides its uplink again and again.
                if self.in_call { tracing::debug!(?bounds, "max bitrate") } else { tracing::info!(bps = bounds.cap, "max bitrate") }
            }
            Command::DropMedia(count) => self.drop_media = self.drop_media.saturating_add(count),
            // As a source that fails: the loop then ends the audio the way it ends a failed one.
            Command::FailAudio(message) => match &self.audio {
                Some(audio) => audio.control.fail(message),
                None => tracing::info!("no audio to fail, it has ended"),
            },
            Command::StreamPreview(tap) => {
                self.stream_preview = tap.map(|tap| StreamPreview::on(tap, &self.control));
                tracing::info!(on = self.stream_preview.is_some(), "stream preview");
            }
            Command::RestartIce(creds, within) => {
                self.link.restart_ice(&mut self.rtc, creds);
                tracing::info!(ms = self.ms_since_open(), within_ms = within.as_millis() as u64, "ice restart");
                if let Some(outcome) = self.restarts.begin(Instant::now(), within) {
                    self.emit(Event::Call(CallNews::IceRestart(outcome)));
                }
            }
            Command::SetPaused(paused) => self.set_paused(paused),
            Command::RequestKeyFrame => self.control.want_key_frame(),
            Command::ReplaceSource(source) => {
                self.leave_source();
                self.pending_source = Some(source);
                tracing::info!(stream = self.stream, "another source");
            }
            Command::AddAudio(wire, binding, reply) => {
                let _ = reply.send(self.add_audio(wire, binding));
            }
            Command::EndAudio => {
                if let Some(frames_sent) = self.end_audio() {
                    tracing::info!(frames_sent, "audio ended as asked, the video goes on");
                }
            }
            Command::SetLayers(caps) => self.set_layers(caps),
            Command::SingleLayer(reply) => {
                let _ = reply.send(self.single_layer());
            }
            Command::Close => {}
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        if paused {
            for layer in &mut self.layers {
                layer.waiting_for_key = true;
            }
        } else {
            self.control.want_key_frame();
        }
        self.hand_bitrates();
        tracing::info!(paused, frames_sent = self.stats.frames_sent, "sending");
    }

    /// Whether the large layer is shed.
    fn shed(&self) -> bool {
        self.layers.len() == 2 && self.caps.is_some_and(|caps| caps.large_bps.is_none())
    }

    fn set_layers(&mut self, caps: LayerCaps) {
        let was_shed = self.shed();
        self.caps = Some(caps);
        self.bounds = Bounds::at(caps.total());
        self.control.set_max_bitrate(self.bounds.limit, self.bounds.cap);
        self.control.set_layer_split(layer_split(self.caps, self.layers.len()));
        if self.shed() != was_shed {
            tracing::info!(shed = !was_shed, "large layer");
            if was_shed {
                self.control.want_key_frame();
            } else {
                // Drop any unsent large-layer packets queued in the pacer so they do not
                // drain the pacing budget or starve the small layer, and ask for a small-layer
                // key frame so receivers can switch down without waiting for a PLI round-trip.
                if let Some(stream) = self.rtc.direct_api().stream_tx(&self.layers[1].ssrc) {
                    stream.clear_send_queue();
                }
                self.layers[1].waiting_for_key = true;
                self.preview_from(0);
                self.control.want_key_frame();
            }
        }
        self.follow_sustain();
        self.hand_bitrates();
        self.update_target();
        tracing::debug!(?caps, "layers");
    }

    /// Takes the small layer away. The large one keeps its SSRCs, its numbers and its rid.
    fn single_layer(&mut self) -> Value {
        if self.layers.len() == 2 {
            let small = self.layers.remove(0);
            self.rtc.direct_api().remove_stream_tx(small.ssrc);
            self.control.set_layer_split(layer_split(self.caps, 1));
            self.follow_sustain();
            self.hand_bitrates();
            tracing::info!(ssrc = *self.layers[0].ssrc, "the large layer alone");
        }
        video_rtp_parameters(&self.wire, &self.mid, &self.layers, &self.cname)
    }

    /// Hands the preview `layer` from its next key frame on.
    fn preview_from(&mut self, layer: u8) {
        self.preview_layer = layer;
        self.preview_layer_0_streak = 0;
        if let Some(preview) = &mut self.stream_preview {
            preview.waiting_for_key = true;
            self.control.want_key_frame();
        }
    }

    /// Lets go of the source: it is stopped and its thread left to end by itself, what it had made
    /// and was not sent is dropped, and the stream waits for a key frame of the next one, which a
    /// new control stands ready for.
    fn leave_source(&mut self) {
        self.control.stop();
        self.frames = None;
        let report = self.control.take_report();
        self.replaced_report.count(&report);
        self.replaced_dropped += std::mem::take(&mut self.source_dropped).load(Ordering::Relaxed);
        // One never started is dropped on a thread too: closing its encoder may take a while.
        let unstarted = self.pending_source.take().and_then(|source| std::thread::Builder::new().name("pylon-media source".into()).spawn(move || drop(source)).ok());
        {
            let mut replaced = self.replaced.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            replaced.retain(|thread| !thread.is_finished());
            replaced.extend(self.source_thread.take().into_iter().chain(unstarted));
        }

        let control = Arc::new(SourceControl::default());
        control.set_target_bitrate(self.control.target_bitrate());
        control.set_max_bitrate(self.bounds.limit, self.bounds.cap);
        control.set_layer_split(layer_split(self.caps, self.layers.len()));
        // A source begins at stream 0: after a codec change it is told the stream and its codec.
        // While one waits for its start, that start tells it.
        if self.stream > 0 && self.waiting.is_none() {
            control.want_codec(self.wire.codec, self.stream);
        }
        self.control = control;
        for layer in &mut self.layers {
            layer.waiting_for_key = true;
        }
        self.preview_layer = 0;
        self.preview_layer_0_streak = 0;
        if let Some(preview) = &mut self.stream_preview {
            preview.waiting_for_key = true;
        }
    }

    /// The source failed or ended. Outside a call that ends the engine, with `fatal`. In one it is
    /// told, with `message`, and the transport and the stream wait for another source.
    fn source_failed(&mut self, fatal: String, message: String) -> Result<(), String> {
        if !self.in_call {
            return Err(fatal);
        }
        tracing::warn!(%message, frames_sent = self.stats.frames_sent, "the source failed, another may be put in its place");
        self.leave_source();
        self.emit(Event::Call(CallNews::SourceFailed { message }));
        Ok(())
    }

    /// Ends the stream being sent (its media and SSRCs go from str0m, nothing more of it is sent)
    /// and declares the next: `wire`'s codec, `numbers`' SSRCs, sequence and timestamps, a mid of
    /// its own, since the node's old source keeps its mid until the new one replaces it. Returns
    /// the new stream's RTP parameters, with the session's CNAME. Its frames wait for
    /// `start_stream`. The audio goes on as it was.
    fn new_stream(&mut self, wire: Wire, numbers: Numbers) -> Value {
        let ended = (self.stream, self.wire.codec.name(), self.stats.frames_sent);
        self.stream += 1;
        let mid_text = self.stream.to_string();
        let mid = Mid::from(mid_text.as_str());
        let mut layers = vec![Layer::only(&numbers)];
        layers[0].waiting_for_key = self.paused;
        {
            let mut api = self.rtc.direct_api();
            api.remove_media(self.mid);
            declare_video(&mut api, mid, &layers);
        }
        let rtp_parameters = video_rtp_parameters(&wire, &mid_text, &layers, &self.cname);
        tracing::info!(
            ended = ended.0,
            ended_codec = ended.1,
            frames_sent = ended.2,
            stream = self.stream,
            mid = %mid_text,
            codec = wire.codec.name(),
            pt = wire.pt,
            rtx_pt = wire.rtx_pt,
            ssrc = numbers.ssrc,
            rtx_ssrc = numbers.rtx_ssrc,
            "new stream"
        );
        self.mid = mid;
        self.waiting = Some(wire.codec);
        self.wire = wire;
        self.layers = layers;
        self.frame_number = 0;
        self.stream_began = Some((Instant::now(), 0));
        // The preview's decoder starts again from the new stream's first frame, a key frame.
        if let Some(preview) = &mut self.stream_preview {
            preview.waiting_for_key = true;
        }
        rtp_parameters
    }

    /// The node has the stream: the source is asked to change to its codec, and the frames it
    /// makes for it from then on go.
    fn start_stream(&mut self) {
        if let Some(codec) = self.waiting.take() {
            tracing::info!(stream = self.stream, codec = codec.name(), "stream started");
            self.control.want_codec(codec, self.stream);
        }
    }

    /// The source's encoder did not open for `stream`: reported for the stream being sent, which
    /// sends nothing until the next codec change. One of a stream already ended is only logged.
    fn encoder_failed(&mut self, stream: u64, message: String) {
        if stream != self.stream {
            tracing::info!(stream, now = self.stream, %message, "the encoder of an ended stream did not open");
            return;
        }
        tracing::warn!(stream, codec = self.wire.codec.name(), %message, "the encoder did not open");
        self.emit(Event::EncoderFailed { codec: self.wire.codec, message });
    }

    fn start_source(&mut self) -> Result<(), String> {
        let Some(mut source) = self.pending_source.take() else {
            return Ok(());
        };
        let (sink, frames, dropped) = frame_channel(FRAME_QUEUE);
        self.frames = Some(frames);
        self.source_dropped = dropped;
        let control = self.control.clone();
        let thread = std::thread::Builder::new()
            .name("pylon-media source".into())
            .spawn(move || {
                let _priority = crate::priority::media_thread();
                source.run(sink, &control)
            })
            .map_err(|e| format!("source thread: {e}"))?;
        self.source_thread = Some(thread);
        tracing::info!("source started");
        Ok(())
    }

    /// Starts the audio's source on a thread of its own once it was given. A thread that does not
    /// start ends the audio alone.
    fn start_audio_source(&mut self) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        let Some(mut source) = audio.pending_source.take() else {
            return;
        };
        let (sink, frames, dropped) = audio_frame_channel(AUDIO_FRAME_QUEUE);
        let control = audio.control.clone();
        let spawned = std::thread::Builder::new().name("pylon-media audio".into()).spawn(move || {
            let _priority = crate::priority::media_thread();
            source.run(sink, &control)
        });
        match spawned {
            Ok(thread) => {
                audio.thread = Some(thread);
                audio.frames = Some(frames);
                audio.dropped = dropped;
                tracing::info!("audio source started");
            }
            Err(error) => self.audio_failed(format!("audio thread: {error}")),
        }
    }

    /// The audio's next packet if one waits. A source gone from its channel has ended, which ends
    /// the audio.
    fn next_audio_frame(&mut self) -> Option<EncodedAudioFrame> {
        let audio = self.audio.as_ref()?;
        match audio.frames.as_ref()?.try_recv() {
            Ok(frame) => Some(frame),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                // A source that failed just before it ended says why.
                let message = audio.control.failure().unwrap_or_else(|| "audio source: ended".into());
                self.audio_failed(message);
                None
            }
        }
    }

    /// The audio failed: it ends, and nothing else.
    fn audio_failed(&mut self, message: String) {
        let Some(frames_sent) = self.end_audio() else {
            return;
        };
        tracing::warn!(%message, frames_sent, "audio ended, the video goes on");
        self.emit(Event::AudioFailed { message });
    }

    /// Ends the audio and nothing else: its source is stopped, its media goes from the transport,
    /// and what it took of the estimate goes back to the video. The frames it sent, `None` when
    /// there was no audio.
    fn end_audio(&mut self) -> Option<u64> {
        let mut audio = self.audio.take()?;
        audio.control.stop();
        audio.frames = None;
        // Not joined here: a source stuck in the OS must not hold up the video.
        self.ended_audio_threads.retain(|thread| !thread.is_finished());
        self.ended_audio_threads.extend(audio.thread.take());
        self.rtc.direct_api().remove_media(audio.mid);
        if let Some(encryption) = &mut self.encryption {
            encryption.audio = None;
        }
        self.hand_bitrates();
        self.update_target();
        Some(audio.stats.frames_sent)
    }

    /// Declares audio beside the video, sealed with `binding` by the encryptor the video has.
    fn add_audio(&mut self, wire: AudioWire, binding: Option<pylon_e2ee::Source>) -> Result<Value, Error> {
        if self.audio.is_some() {
            return Err(Error::InvalidState("the audio is on"));
        }
        let taken: Vec<u32> = self.layers.iter().flat_map(|layer| [*layer.ssrc, *layer.rtx_ssrc]).collect();
        let numbers = Numbers::pick_beside(&taken)?;
        let mid = wire::audio_mid(self.audios);
        self.audios += 1;
        declare_audio(&mut self.rtc.direct_api(), mid.as_str().into(), &numbers);
        if let Some(encryption) = &mut self.encryption {
            encryption.audio = binding;
        }
        let rtp_parameters = wire.rtp_parameters_on(&mid, numbers.ssrc, &self.cname);
        tracing::info!(%mid, pt = wire.pt, ssrc = numbers.ssrc, first_seq = numbers.seq, bitrate = wire.bitrate, ptime_ms = wire.ptime_ms, "audio added");
        self.audio = Some(AudioSend::new(mid.as_str().into(), wire, &numbers, Instant::now()));
        self.hand_bitrates();
        self.update_target();
        Ok(rtp_parameters)
    }

    /// Seals and sends one audio packet. One that does not seal is dropped, never sent in the
    /// clear, and the next steps its timestamp by its capture time.
    fn send_audio_frame(&mut self, frame: EncodedAudioFrame) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        if self.paused {
            audio.clock.dropped();
            return;
        }
        let data = match self.encryption.as_mut().map(|encryption| encryption.seal_audio(&frame.data)) {
            None => frame.data,
            Some(Some(Ok(sealed))) => sealed,
            Some(sealed) => {
                audio.stats.frames_dropped_encryption += 1;
                audio.clock.dropped();
                if let Some(Err(error)) = sealed
                    && !self.encrypt_errors_logged.contains(&error)
                {
                    self.encrypt_errors_logged.push(error);
                    tracing::warn!(%error, "audio frame dropped, encryption failed");
                }
                return;
            }
        };
        let (rtp_time, marker) = audio.clock.stamp(frame.capture_time, frame.samples, frame.discontinuity);
        // As for video: never a wallclock in the future. The sender reports follow the capture
        // clock through it, drift and all.
        let wallclock = frame.capture_time.min(Instant::now());
        let mut api = self.rtc.direct_api();
        let Some(stream) = api.stream_tx(&audio.ssrc) else {
            drop(api);
            self.audio_failed("the declared audio stream is gone".into());
            return;
        };
        stream.write_rtp(RtpWrite::new(audio.wire.pt.into(), SeqNo::from(audio.seq), rtp_time, wallclock, data).marker(marker).nackable(false));
        audio.seq += 1;
        audio.stats.frames_sent += 1;
        audio.stats.silence_frames_sent += u64::from(frame.silence);
    }

    /// The rate to sustain with padding: what the source asks, and what a shed large layer seeks.
    /// Paused, none: the uplink is the others'.
    fn sustain_asked(&self) -> u64 {
        if self.paused { 0 } else { self.control.sustain_bitrate().max(self.seeking()) }
    }

    /// The rate a shed large layer needs the estimate to reach, 0 for none.
    fn seeking(&self) -> u64 {
        self.caps.filter(|_| self.shed()).map_or(0, |caps| caps.seek_bps)
    }

    /// The most that is sustained with padding: the video's cap, or what a shed large layer seeks,
    /// which is more than the small one may send. Held to the small layer's cap the padding would
    /// never show that there is room for the large one.
    fn sustain_max(&self) -> u64 {
        self.bounds.cap.max(self.seeking())
    }

    /// The maximum as the estimator gets it: that, or what the video is to look for.
    fn estimator_max(&self) -> u64 {
        self.sustain_max().max(self.bounds.ceiling(self.paused))
    }

    /// What str0m's estimator is to have now.
    fn bitrates(&self) -> (Bitrate, Bitrate) {
        let sustain = self.sustain.asked.min(self.sustain_max());
        estimator_bitrates(sustain, self.estimator_max(), self.audio.as_ref().map(|audio| &audio.wire))
    }

    /// Hands a changed sustain rate to str0m, keeping the desired rate.
    fn follow_sustain(&mut self) {
        if let Some(minimum) = self.sustain.changed(self.sustain_asked(), self.sustain_max()) {
            self.hand_bitrates();
            // At debug: the pipeline hands a change on only when it matters.
            tracing::debug!(bps = minimum.as_u64(), "sustain bitrate");
        }
    }

    /// Hands str0m's estimator the sustain rate and the ceiling as they are now.
    fn hand_bitrates(&mut self) {
        let (floor, ceiling) = self.bitrates();
        self.rtc.bwe().set_bitrate(floor, ceiling);
    }

    fn update_target(&mut self) {
        let estimate = self.estimate.unwrap_or(self.start);
        // While the audio is on, its bitrate and packet overhead are not the video's to take.
        let reserve = audio_reserve(self.audio.as_ref().map(|audio| &audio.wire));
        self.control.set_target_bitrate(target(estimate.saturating_sub(reserve), self.bounds.cap));
    }

    fn transmit(&mut self, transmit: Transmit) {
        let data: &[u8] = &transmit.contents;
        // SRTP leaves the RTP header readable. RTCP packet types land in 192..=223.
        if data.len() >= 12 && (128..192).contains(&data[0]) && !(192..=223).contains(&data[1]) {
            let pt = data[1] & 0x7f;
            if pt == self.wire.pt {
                if self.drop_media > 0 {
                    self.drop_media -= 1;
                    return;
                }
                self.stats.media_packets_sent += 1;
                self.stats.media_bytes_sent += data.len() as u64;
            } else if pt == self.wire.rtx_pt {
                self.stats.rtx_packets_sent += 1;
                self.stats.rtx_bytes_sent += data.len() as u64;
            } else if let Some(audio) = self.audio.as_mut().filter(|audio| audio.wire.pt == pt) {
                audio.stats.packets_sent += 1;
                audio.stats.bytes_sent += data.len() as u64;
            }
        }
        if !self.in_call {
            self.link.send(data, transmit.destination);
        } else if let Some(lost) = self.link.send_watching(data, transmit.destination, &mut self.route) {
            tracing::warn!(error = %lost.error, address_gone = lost.address_gone, "no route to the node");
            self.emit(Event::Call(CallNews::RouteLost(lost)));
        }
    }

    /// Tells how the restart under way ended.
    fn restart_ended(&mut self, outcome: IceRestartOutcome) {
        let ms = self.restarts.began().map(|at| at.elapsed().as_millis() as u64);
        tracing::info!(?outcome, ms_since_restart = ms, "ice restart ended");
        self.emit(Event::Call(CallNews::IceRestart(outcome)));
    }

    fn rtc_event(&mut self, event: RtcEvent) {
        match event {
            RtcEvent::Connected => {
                self.connected = true;
                self.next_stats = Instant::now() + STATS_INTERVAL;
                let version = self.rtc.direct_api().dtls_protocol_version();
                self.stats.dtls_version = version.map(|v| format!("{v:?}"));
                tracing::info!(ms = self.ms_since_open(), dtls = ?self.stats.dtls_version, "connected");
                self.emit(Event::Connected);
            }
            RtcEvent::IceConnectionStateChange(state) => {
                let state = link::ice_state(state);
                tracing::info!(?state, ms = self.ms_since_open(), "ice");
                self.emit(Event::IceState(state));
                if let Some(outcome) = self.restarts.ice(state) {
                    self.restart_ended(outcome);
                }
                // A pair given up while the call still waits for it (to connect at all, or a restart
                // to connect within its limit) is checked again: the call's limit decides when the
                // path is dead, not the few seconds of the quick timing.
                if self.in_call && state == IceState::Disconnected && (!self.connected || self.restarts.under_way()) {
                    tracing::info!(connected = self.connected, "ice: checking the pair again");
                    self.link.recheck(&mut self.rtc);
                }
            }
            RtcEvent::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                self.estimate = Some(estimate.as_u64());
                self.update_target();
            }
            RtcEvent::KeyframeRequest(request) => {
                self.control.want_key_frame();
                let kind = match request.kind {
                    KeyframeRequestKind::Pli => KeyFrameKind::Pli,
                    KeyframeRequestKind::Fir => KeyFrameKind::Fir,
                };
                tracing::debug!(?kind, "key frame request");
                self.emit(Event::KeyFrameRequest(kind));
            }
            RtcEvent::MediaEgressStats(report) => {
                let audio = self.audio.as_ref().map(|audio| &*audio.control);
                egress_stats(&report, self.mid, audio, &mut self.stats);
                if self.caps.is_some() && report.mid == self.mid {
                    self.layer_stats(&report);
                }
            }
            RtcEvent::PeerStats(stats) => {
                if let Some(rtt) = stats.rtt {
                    self.stats.rtt_ms = Some(rtt.as_secs_f64() * 1000.0);
                }
                if let Some(loss) = stats.egress_loss_fraction {
                    self.stats.loss_fraction = Some(loss);
                }
            }
            _ => {}
        }
    }

    /// One layer's egress report, after `egress_stats` took it as the video's: the requests counted
    /// are those of every layer, the loss is the worst of the layers sent.
    fn layer_stats(&mut self, report: &MediaEgressStats) {
        let shed = self.shed();
        if let Some(layer) = self.layers.iter_mut().find(|layer| layer.rid.map(Rid::from) == report.rid) {
            layer.reported = (report.nacks, report.plis, report.firs, report.loss.or(layer.reported.3));
        }
        let sum = |of: fn(&Layer) -> u64| self.layers.iter().map(of).sum();
        self.stats.nacks = sum(|layer| layer.reported.0);
        self.stats.plis = sum(|layer| layer.reported.1);
        self.stats.firs = sum(|layer| layer.reported.2);
        let losses = self.layers.iter().filter(|layer| !(shed && layer.number == 1)).filter_map(|layer| layer.reported.3);
        self.stats.loss_fraction = losses.reduce(f32::max).or(self.stats.loss_fraction);
    }

    /// Reads str0m's send queue (it refreshes its snapshot on every poll), for the source's
    /// backlog rule and the statistics. A shed large layer is excluded so stale bytes from it
    /// never block the small layer.
    fn sample_queue(&mut self) {
        let shed = self.shed();
        let mut api = self.rtc.direct_api();
        let (mut packets, mut bytes) = (0, 0);
        let mut per_layer = [0u64; 2];
        for layer in &self.layers {
            if layer.number == 1 && shed {
                continue;
            }
            if let Some(queue) = api.stream_tx(&layer.ssrc).and_then(|stream| stream.queue_info()) {
                let layer_bytes = queue.byte_size() as u64;
                packets += queue.packet_count() as u64;
                bytes += layer_bytes;
                if let Some(slot) = per_layer.get_mut(usize::from(layer.number)) {
                    *slot = layer_bytes;
                }
            }
        }
        self.queue = QueueSample {
            packets,
            bytes,
            ms: queue_ms(bytes, self.control.target_bitrate()),
        };
        self.queue_max = self.queue_max.max(self.queue);
        if self.layers.len() == 2 {
            self.control.set_layer_queued_bytes(per_layer);
        } else {
            self.control.set_queued_bytes(bytes);
        }
    }

    fn emit_stats(&mut self) {
        let mut report = self.control.take_report();
        report.count(&self.replaced_report);
        let (encode_ms_median, encode_ms_max) = median_max(&mut report.encode_ms);
        let mut stats = self.stats.clone();
        stats.codec = self.wire.codec.name();
        stats.ms_since_open = self.ms_since_open();
        stats.frames_dropped_source = self.replaced_dropped + self.source_dropped.load(Ordering::Relaxed);
        stats.queued_packets = self.queue.packets;
        stats.queued_packets_max = self.queue_max.packets;
        stats.queued_bytes = self.queue.bytes;
        stats.queued_bytes_max = self.queue_max.bytes;
        stats.queued_ms_max = self.queue_max.ms;
        stats.bandwidth_estimate_bps = self.estimate;
        stats.target_bitrate_bps = self.control.target_bitrate();
        stats.sustain_bitrate_bps = self.bitrates().0.as_u64();
        stats.frames_skipped_backlog = report.frames_skipped_backlog;
        stats.frames_skipped_rate = report.frames_skipped_rate;
        stats.frame_rate_divisor = report.frame_rate_divisor;
        stats.encoded_width = report.encoded_size.map(|(width, _)| width);
        stats.encoded_height = report.encoded_size.map(|(_, height)| height);
        stats.size_steps_down = report.size_steps_down;
        stats.size_steps_up = report.size_steps_up;
        stats.encoder_bitrate_bps = report.encoder_bitrate_bps;
        stats.encoder_output_bps = report.encoder_output_bps;
        stats.encode_ms_median = encode_ms_median;
        stats.encode_ms_max = encode_ms_max;
        stats.key_frames_forced = report.key_frames_forced;
        stats.key_frames_repeated = report.key_frames_repeated;
        if let Some(capture) = &report.capture {
            let (median, max) = median_max(&mut report.capture_delay_ms);
            stats.capture_frames_delivered = Some(capture.frames_delivered);
            stats.capture_frames_taken = Some(capture.frames_taken);
            stats.capture_frames_dropped_rate = Some(capture.frames_dropped_rate);
            stats.capture_buffer_path = Some(capture.buffer_path);
            stats.capture_delay_ms_median = median;
            stats.capture_delay_ms_max = max;
            stats.capture_frames_untimed = Some(capture.frames_untimed);
        }
        let frame = interval_summary(&mut report.frame_interval_ms);
        stats.frame_interval_ms_median = frame.map(|(median, _, _)| median);
        stats.frame_interval_ms_p95 = frame.map(|(_, p95, _)| p95);
        stats.frame_interval_ms_max = frame.map(|(_, _, max)| max);
        stats.frame_gaps_long = report.frame_gaps_long;
        let send = interval_summary(&mut self.send_intervals);
        stats.send_interval_ms_p95 = send.map(|(_, p95, _)| p95);
        stats.send_interval_ms_max = send.map(|(_, _, max)| max);
        self.send_intervals.clear();
        self.queue_max = self.queue;
        stats.audio = self.audio.as_mut().map(|audio| audio.take_stats(Instant::now()));
        stats.encoder = report.encoder;
        stats.hardware = report.hardware;
        stats.layers = report.layers;
        self.emit(Event::Stats(stats));
    }

    /// Whether the preview takes a frame of `layer`. A higher active layer takes its place; if the
    /// current upper layer is shed, absent, or stops arriving for several consecutive layer 0
    /// frames, fall back to layer 0 so the local preview does not freeze.
    fn preview_wants(&mut self, layer: u8, key: bool) -> bool {
        const LAYER_0_FALLBACK_STREAK: u32 = 3;
        if self.preview_layer > 0 && (self.shed() || !self.layers.iter().any(|l| l.number == self.preview_layer)) {
            self.preview_from(0);
        }
        if layer > self.preview_layer {
            self.preview_layer = layer;
            self.preview_layer_0_streak = 0;
            if let Some(preview) = &mut self.stream_preview {
                preview.waiting_for_key = true;
            }
        } else if layer == self.preview_layer {
            self.preview_layer_0_streak = 0;
        } else if layer == 0 && self.preview_layer > 0 {
            self.preview_layer_0_streak += 1;
            if self.preview_layer_0_streak >= LAYER_0_FALLBACK_STREAK {
                self.preview_from(0);
            }
        }
        layer == self.preview_layer && self.stream_preview.as_ref().is_some_and(|preview| preview.wants(key))
    }

    fn preview_frame(&mut self, data: Vec<u8>, key: bool, capture_time: Instant) {
        let Some(preview) = &mut self.stream_preview else {
            return;
        };
        let t_ms = capture_time.saturating_duration_since(self.opened_at).as_secs_f64() * 1000.0;
        let frame = PreviewFrame { codec: self.wire.codec, key, t_ms: round_ms(t_ms), data };
        preview.hand(frame, &self.control, Instant::now());
    }

    fn send_frame(&mut self, frame: EncodedFrame) -> Result<(), String> {
        // Frames of an ended stream, and any made before the source took a codec change, are
        // dropped: the stream that follows starts with a key frame of its own.
        if frame.stream != self.stream {
            if let Some((_, dropped)) = &mut self.stream_began {
                *dropped += 1;
            }
            return Ok(());
        }
        if let Some((began, dropped)) = self.stream_began.take() {
            tracing::info!(stream = self.stream, key = frame.key, dropped, ms = began.elapsed().as_secs_f64() * 1000.0, "first frame of the stream");
        }
        // A frame of a layer that is not sent (shed, taken away, or never there) goes no further.
        let sent = self.layers.iter().position(|layer| layer.number == frame.layer);
        let Some(layer) = sent.filter(|_| !(frame.layer == 1 && self.shed())) else {
            return Ok(());
        };
        let wanted = self.preview_wants(frame.layer, frame.key);
        // Before the seal, so what is not sent takes no counter: nothing while paused, and after
        // frames that were not sent nothing that refers to them.
        if self.paused || (self.layers[layer].waiting_for_key && !frame.key) {
            if wanted {
                self.preview_frame(frame.data, frame.key, frame.capture_time);
            }
            return Ok(());
        }
        let codec = match self.wire.codec {
            VideoCodec::H264 | VideoCodec::H264High => Codec::H264,
            VideoCodec::Av1 => Codec::Av1,
        };
        // The one place a video frame is sealed, whichever layer it is of.
        let sealed = match &mut self.encryption {
            None => None,
            Some(encryption) => match encryption.seal_video(codec, &frame.data) {
                Ok(sealed) => Some(sealed),
                Err(error) => {
                    // Dropped, never sent in the clear. The frames after it refer to it, so a
                    // key frame is asked for.
                    self.stats.frames_dropped_encryption += 1;
                    self.control.want_key_frame();
                    if !self.encrypt_errors_logged.contains(&error) {
                        self.encrypt_errors_logged.push(error);
                        tracing::warn!(%error, "frame dropped, encryption failed");
                    }
                    return Ok(());
                }
            },
        };
        // The sharer's preview gets the frame in the clear as it goes to the packetizer:
        // the plaintext itself when it was encrypted, a copy when it is sent plain.
        let data = match sealed {
            Some(sealed) => {
                if wanted {
                    self.preview_frame(frame.data, frame.key, frame.capture_time);
                }
                sealed
            }
            None => {
                if wanted {
                    self.preview_frame(frame.data.clone(), frame.key, frame.capture_time);
                }
                frame.data
            }
        };
        let payloads = match self.wire.codec {
            VideoCodec::H264 | VideoCodec::H264High => h264::packetize(&data, PAYLOAD_LIMIT),
            VideoCodec::Av1 => match av1::packetize(&data, frame.key, PAYLOAD_LIMIT) {
                Ok(payloads) => payloads,
                Err(error) => {
                    tracing::warn!(%error, bytes = data.len(), "frame that is not OBUs dropped");
                    // The frames after it refer to it. Dropped here, so it is warned of once.
                    self.control.want_key_frame();
                    return Ok(());
                }
            },
        };
        if payloads.is_empty() {
            match self.wire.codec {
                VideoCodec::H264 | VideoCodec::H264High => tracing::warn!(bytes = data.len(), "frame without NAL units dropped"),
                VideoCodec::Av1 => tracing::warn!(bytes = data.len(), "frame without OBUs to send dropped"),
            }
            // The frames after it refer to it, as after an encryption failure.
            self.control.want_key_frame();
            return Ok(());
        }
        let layer = &mut self.layers[layer];
        layer.waiting_for_key = false;
        let rtp_time = layer.rtp_clock.at(frame.capture_time);
        // str0m is never handed a wallclock in the future: a sender report made before it would
        // carry RTP time 0. The RTP timestamp keeps the capture time.
        let wallclock = frame.capture_time.min(Instant::now());
        let pt = self.wire.pt.into();
        let last = payloads.len() - 1;
        // AV1: a Dependency Descriptor on every packet.
        let descriptors = match self.wire.codec {
            VideoCodec::H264 | VideoCodec::H264High => Vec::new(),
            VideoCodec::Av1 => DependencyDescriptor::for_frame(frame.key, self.frame_number, payloads.len()),
        };

        let mut api = self.rtc.direct_api();
        let stream = api.stream_tx(&layer.ssrc).ok_or("the declared stream is gone")?;
        for (index, payload) in payloads.into_iter().enumerate() {
            let mut write = RtpWrite::new(pt, SeqNo::from(layer.seq), rtp_time, wallclock, payload)
                .marker(index == last)
                .nackable(true);
            if let Some(descriptor) = descriptors.get(index) {
                let mut ext_vals = ExtensionValues::default();
                ext_vals.user_values.set(DependencyDescriptorBytes(descriptor.to_bytes()));
                write = write.ext_vals(ext_vals);
            }
            stream.write_rtp(write);
            layer.seq += 1;
        }
        self.frame_number = self.frame_number.wrapping_add(1);
        let now = Instant::now();
        if let Some(last) = self.last_send.replace(now) {
            self.send_intervals.push(now.saturating_duration_since(last).as_secs_f64() * 1000.0);
        }
        self.stats.frames_sent += 1;
        self.stats.key_frames_sent += u64::from(frame.key);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{E2eeParams, FileSource, SourceBinding, VideoParams, wire};
    use crate::stand_in::{Act, Seen, loopback_node, run_node};
    pub(crate) use crate::stand_in::{StandInSocket, stun_remote_ufrag};
    use serde_json::json;
    use std::{
        net::UdpSocket,
        sync::atomic::AtomicBool,
    };
    use str0m::{
        config::Fingerprint,
        ice::IceCreds,
        net::{Protocol, Receive},
        rtp::RtpPacket,
    };

    pub(crate) fn params() -> OpenParams {
        OpenParams {
            router_rtp_capabilities: serde_json::from_str(include_str!("../testdata/router_rtp_capabilities.json")).unwrap(),
            transport: serde_json::from_str(include_str!("../testdata/transport.json")).unwrap(),
            e2ee: None,
            video: VideoParams { start_bitrate: 1_500_000, max_bitrate: 8_000_000, codec: VideoCodec::H264 },
            audio: None,
        }
    }

    #[test]
    fn open_with_av1() {
        let mut av1 = params();
        av1.video.codec = VideoCodec::Av1;
        // The H264-only router has no AV1.
        assert!(Engine::open(av1.clone()).is_err());
        av1.router_rtp_capabilities = serde_json::from_str(include_str!("../testdata/router_rtp_capabilities_av1.json")).unwrap();
        let (mut engine, opened, events) = Engine::open(av1).unwrap();
        let rtp = &opened.rtp_parameters;
        assert_eq!(rtp["codecs"][0]["mimeType"], "video/AV1");
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], rtp["codecs"][0]["payloadType"]);
        assert!(rtp["headerExtensions"].as_array().unwrap().iter().any(|e| e["uri"] == DEPENDENCY_DESCRIPTOR_URI && e["id"] == 7));
        engine.close();
        assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
    }

    #[test]
    fn open_with_h264_high() {
        let mut high = params();
        high.video.codec = VideoCodec::H264High;
        // The router of the test data has Baseline only.
        let Err(error) = Engine::open(high.clone()) else {
            panic!("opened without a High entry");
        };
        assert!(error.to_string().contains("H264High"), "{error}");
        high.router_rtp_capabilities = router_with_high();
        let (mut engine, opened, events) = Engine::open(high).unwrap();
        let rtp = &opened.rtp_parameters;
        assert_eq!(rtp["codecs"][0]["mimeType"], "video/H264");
        assert_eq!(rtp["codecs"][0]["payloadType"], 102);
        assert_eq!(rtp["codecs"][0]["parameters"]["profile-level-id"], "640034");
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], 102);
        assert_eq!(rtp["codecs"][1]["payloadType"], 103);
        engine.close();
        assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
    }

    /// The node's router: the test data's Baseline entry (100, its RTX 101), then High (102, 103).
    pub(crate) fn router_with_high() -> Value {
        let mut caps = params().router_rtp_capabilities;
        let codecs = caps["codecs"].as_array_mut().unwrap();
        let mut entry = codecs[0].clone();
        entry["parameters"]["profile-level-id"] = json!("640034");
        entry["preferredPayloadType"] = json!(102);
        let mut rtx = codecs[1].clone();
        rtx["parameters"]["apt"] = json!(102);
        rtx["preferredPayloadType"] = json!(103);
        codecs.extend([entry, rtx]);
        caps
    }

    /// One media packet the loopback node received: payload type, SSRC, mid (while sent), the
    /// payload's first bytes.
    type Received = (u8, u32, Option<String>, Vec<u8>);

    fn head_of(packet: &RtpPacket) -> Received {
        let mid = packet.header.ext_vals.mid.map(|mid| mid.to_string());
        let head = packet.payload[..packet.payload.len().min(4)].to_vec();
        (*packet.header.payload_type, *packet.header.ssrc, mid, head)
    }

    /// Runs the loopback node until `stop`, handing over each media packet of `pts` as `map`
    /// makes it.
    fn run_loopback_node<T>(mut rtc: Rtc, socket: UdpSocket, stop: &AtomicBool, pts: &[u8], received: Sender<T>, map: fn(&RtpPacket) -> T) {
        let socket = StandInSocket::new(socket);
        let local = socket.local_addr().unwrap();
        let mut buffer = vec![0u8; 2000];
        let mut told = false;
        while !stop.load(Ordering::Relaxed) {
            let timeout = loop {
                match rtc.poll_output().unwrap() {
                    Output::Timeout(at) => break at,
                    Output::Transmit(transmit) => {
                        let _ = socket.send_to(&transmit.contents, transmit.destination);
                    }
                    Output::Event(RtcEvent::RtpPacket(packet)) if pts.contains(&*packet.header.payload_type) => {
                        let _ = received.send(map(&packet));
                    }
                    Output::Event(_) => {}
                }
            };
            if let Ok((len, source)) = socket.recv_from(&mut buffer) {
                // str0m answers only a peer whose ufrag it was told, which the node does not check:
                // it is taken from the engine's first binding request.
                if !told
                    && let Some(ufrag) = stun_remote_ufrag(&buffer[..len])
                {
                    rtc.direct_api().set_remote_ice_credentials(IceCreds { ufrag, pass: String::new() });
                    told = true;
                }
                if let Ok(receive) = Receive::new(Protocol::Udp, source, local, &buffer[..len]) {
                    rtc.handle_input(Input::Receive(Instant::now(), receive)).unwrap();
                }
            }
            let now = Instant::now();
            if timeout <= now {
                rtc.handle_input(Input::Timeout(now)).unwrap();
            }
        }
    }

    /// Whether an H264 payload starts a key frame: a STAP-A whose first unit is an SPS, or an IDR.
    fn starts_key_frame(head: &[u8]) -> bool {
        match head.first().map(|b| b & 0x1f) {
            Some(24) => head.get(3).is_some_and(|b| b & 0x1f == 7),
            Some(5) => true,
            _ => false,
        }
    }

    #[test]
    fn a_codec_change_sends_the_next_stream_on_the_same_connection() {
        let caps = router_with_high();
        let (mut node, socket, transport) = loopback_node(&caps);
        let mut high = params();
        high.router_rtp_capabilities = caps;
        high.transport = transport;
        high.video.codec = VideoCodec::H264High;
        let (mut engine, opened, events) = Engine::open(high).unwrap();
        let fingerprint = opened.dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
        let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        {
            let mut api = node.direct_api();
            api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
            api.start_dtls(false).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (received_tx, received) = mpsc::channel();
        let running = {
            let stop = stop.clone();
            std::thread::spawn(move || run_loopback_node(node, socket, &stop, &[100, 102], received_tx, head_of))
        };
        let next = || received.recv_timeout(Duration::from_secs(5)).expect("a media packet");

        // A key frame (SPS, PPS, IDR) and three delta frames, looping, 60 a second.
        let mut file = Vec::new();
        for (n, nal) in [&[0x67u8, 0x42, 0xc0, 0x34][..], &[0x68, 0xce, 0x3c, 0x80], &[0x65, 1, 2, 3], &[0x41, 1], &[0x41, 2], &[0x41, 3]].into_iter().enumerate() {
            file.extend_from_slice(if n < 3 { &[0, 0, 0, 1][..] } else { &[0, 0, 1][..] });
            file.extend_from_slice(nal);
        }
        engine.start(Box::new(FileSource::from_annex_b(&file, 60).unwrap())).unwrap();
        let first_ssrc = opened.rtp_parameters["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
        let first: Vec<Received> = (0..6).map(|_| next()).collect();
        assert!(first.iter().all(|(pt, ssrc, mid, _)| *pt == 102 && *ssrc == first_ssrc && mid.as_deref().is_none_or(|mid| mid == "0")), "{first:?}");

        // The new stream: Baseline's entry, new SSRCs, the next mid.
        let rtp = engine.set_codec(VideoCodec::H264).unwrap();
        assert_eq!(rtp["mid"], "1");
        assert_eq!(rtp["codecs"][0]["payloadType"], 100);
        assert_eq!(rtp["codecs"][0]["parameters"]["profile-level-id"], "420034");
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], 100);
        let ssrc = rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
        let rtx = rtp["encodings"][0]["rtx"]["ssrc"].as_u64().unwrap();
        assert!(ssrc != first_ssrc && rtx != opened.rtp_parameters["encodings"][0]["rtx"]["ssrc"].as_u64().unwrap());
        // Until the node has it nothing of either stream goes, beyond what was on its way.
        std::thread::sleep(Duration::from_millis(200));
        let between: Vec<Received> = received.try_iter().collect();
        assert!(between.iter().all(|(_, s, _, _)| *s == first_ssrc), "{between:?}");
        assert!(between.len() <= 4, "{between:?}");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(received.try_iter().count(), 0);

        engine.start_stream().unwrap();
        let after: Vec<Received> = (0..6).map(|_| next()).collect();
        assert!(after.iter().all(|(pt, s, _, _)| *pt == 100 && *s == ssrc), "{after:?}");
        assert_eq!(after[0].2.as_deref(), Some("1"));
        assert!(starts_key_frame(&after[0].3), "{after:?}");
        assert!(!starts_key_frame(&after[1].3), "{after:?}");
        // The statistics name the new stream's codec.
        let deadline = Instant::now() + Duration::from_secs(3);
        let stats = loop {
            match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Event::Stats(stats)) if stats.codec == "H264" => break stats,
                Ok(_) => {}
                Err(error) => panic!("no stats of the new stream: {error}"),
            }
        };
        assert!(stats.key_frames_sent >= 2);

        stop.store(true, Ordering::Relaxed);
        running.join().unwrap();
        engine.close();
        assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
    }

    #[test]
    fn a_codec_the_router_lacks_is_refused_before_anything_changes() {
        let (mut engine, opened, events) = Engine::open(params()).unwrap();
        assert!(matches!(engine.set_codec(VideoCodec::H264High), Err(Error::InvalidParameters(m)) if m.contains("router has no H264High")));
        assert!(engine.set_codec(VideoCodec::Av1).is_err());
        // The same codec again is a new stream too.
        let rtp = engine.set_codec(VideoCodec::H264).unwrap();
        assert_eq!(rtp["mid"], "1");
        assert_ne!(rtp["encodings"][0]["ssrc"], opened.rtp_parameters["encodings"][0]["ssrc"]);
        assert_eq!(engine.set_codec(VideoCodec::H264).unwrap()["mid"], "2");
        engine.close();
        assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
        assert_eq!(engine.set_codec(VideoCodec::H264), Err(Error::Closed));
    }

    #[test]
    fn the_descriptor_serializer_writes_what_it_is_given() {
        let serializer = DependencyDescriptorSerializer;
        let mut ev = ExtensionValues::default();
        let mut buf = [0u8; 32];
        // Nothing given, nothing written: str0m leaves the extension out.
        assert_eq!(serializer.write_to(&mut buf, &ev), 0);
        let bytes = DependencyDescriptor { start_of_frame: true, end_of_frame: true, key: true, frame_number: 9, structure: true }.to_bytes();
        ev.user_values.set(DependencyDescriptorBytes(bytes.clone()));
        assert_eq!(serializer.write_to(&mut buf, &ev), 9);
        assert_eq!(&buf[..9], &bytes[..]);
        assert!(!serializer.requires_two_byte_form(&ev));
        assert!(serializer.is_video() && !serializer.is_audio());
        assert_eq!(serializer.write_to(&mut buf[..4], &ev), 0);
    }

    #[test]
    fn open_signals_what_it_sends() {
        let (mut engine, opened, events) = Engine::open(params()).unwrap();
        assert_eq!(opened.dtls_parameters["role"], "client");
        assert_eq!(opened.dtls_parameters["fingerprints"][0]["algorithm"], "sha-256");
        let encoding = &opened.rtp_parameters["encodings"][0];
        let (ssrc, rtx) = (encoding["ssrc"].as_u64().unwrap(), encoding["rtx"]["ssrc"].as_u64().unwrap());
        assert!(ssrc != 0 && rtx != 0 && ssrc != rtx);
        assert_eq!(opened.rtp_parameters["rtcp"]["cname"].as_str().unwrap().len(), 20);
        assert!(engine.set_key(1, 1, [0; KEY_LEN]).is_err());
        assert!(engine.set_max_bitrate(0).is_err());
        engine.close();
        let last = events.iter().last();
        assert_eq!(last, Some(Event::Closed(CloseReason::Requested)));
        assert_eq!(engine.set_max_bitrate(1), Err(Error::Closed));
    }

    #[test]
    fn bad_parameters_are_errors() {
        let mut no_h264 = params();
        no_h264.router_rtp_capabilities = json!({ "codecs": [] });
        assert!(Engine::open(no_h264).is_err());

        let mut bad_transport = params();
        bad_transport.transport["ice_candidates"] = Value::Null;
        assert!(Engine::open(bad_transport).is_err());

        let mut zero = params();
        zero.video.max_bitrate = 0;
        assert!(Engine::open(zero).is_err());

        let e2ee = E2eeParams {
            format: 1,
            epoch: 0,
            key: [7; KEY_LEN],
            kid: 1,
            counter: 0,
            source: SourceBinding { tag: 3, stream_key: None },
        };
        let mut bad_binding = params();
        bad_binding.e2ee = Some(e2ee.clone());
        assert!(Engine::open(bad_binding).is_err());

        let mut bad_format = params();
        bad_format.e2ee = Some(E2eeParams { format: 9, source: SourceBinding { tag: 2, stream_key: None }, ..e2ee.clone() });
        assert!(Engine::open(bad_format).is_err());

        let mut good = params();
        good.e2ee = Some(E2eeParams { source: SourceBinding { tag: 2, stream_key: None }, ..e2ee });
        let (engine, _, _) = Engine::open(good).unwrap();
        assert!(engine.set_key(1, 1, [8; KEY_LEN]).is_ok());
        assert!(engine.set_key(2, 1, [8; KEY_LEN]).is_err());
    }

    #[test]
    fn numbers_follow_the_rules() {
        for _ in 0..1000 {
            let n = Numbers::pick().unwrap();
            assert!(n.ssrc != 0 && n.rtx_ssrc != 0 && n.ssrc != n.rtx_ssrc);
            assert!((1..=32767).contains(&n.seq));
        }
    }

    #[test]
    fn interval_summaries() {
        // Fewer than two: none.
        assert_eq!(interval_summary(&mut []), None);
        assert_eq!(interval_summary(&mut [16.7]), None);
        // 1 to 20 in any order: median the 11th, p95 the 19th by nearest rank, max 20.
        let mut list: Vec<f64> = (1..=20).rev().map(f64::from).collect();
        assert_eq!(interval_summary(&mut list), Some((11.0, 19.0, 20.0)));
        // 59 steady frames and one stall: the median and p95 stay, the max shows it.
        let mut list = vec![16.6667; 59];
        list.push(100.0);
        assert_eq!(interval_summary(&mut list), Some((16.667, 16.667, 100.0)));
        // Alternating 17 and 33 ms: the p95 shows what the mean of 25 hides.
        let mut list: Vec<f64> = (0..60).map(|n| if n % 2 == 0 { 17.0 } else { 33.0 }).collect();
        assert_eq!(interval_summary(&mut list), Some((33.0, 33.0, 33.0)));
        let mut two = [40.0, 10.0];
        assert_eq!(interval_summary(&mut two), Some((40.0, 40.0, 40.0)));
    }

    #[test]
    fn the_stream_preview_waits_for_a_key_frame_and_a_drop_asks_for_one() {
        use std::sync::Mutex;
        let control = SourceControl::default();
        let handed = Arc::new(Mutex::new(Vec::new()));
        let takes = Arc::new(AtomicBool::new(true));
        let tap: PreviewTap = {
            let (handed, takes) = (handed.clone(), takes.clone());
            Box::new(move |frame: PreviewFrame| {
                if !takes.load(Ordering::Relaxed) {
                    return false;
                }
                handed.lock().unwrap().push((frame.key, frame.data));
                true
            })
        };
        let frame = |key, n| PreviewFrame { codec: VideoCodec::H264, key, t_ms: 0.0, data: vec![n] };
        let now = Instant::now();
        // Turned on: a key frame is asked for, and nothing goes before one.
        let mut preview = StreamPreview::on(tap, &control);
        assert!(control.take_key_frame_wanted());
        assert!(!preview.wants(false));
        assert!(preview.wants(true));
        preview.hand(frame(true, 1), &control, now);
        assert!(preview.wants(false));
        preview.hand(frame(false, 2), &control, now);
        assert!(!control.take_key_frame_wanted());
        // The host does not take one: dropped for the preview, a key frame asked for, and the
        // frames after it wait for that key frame.
        takes.store(false, Ordering::Relaxed);
        preview.hand(frame(false, 3), &control, now);
        assert!(control.take_key_frame_wanted());
        assert!(!preview.wants(false));
        takes.store(true, Ordering::Relaxed);
        assert!(preview.wants(true));
        preview.hand(frame(true, 4), &control, now);
        assert!(preview.wants(false));
        assert!(!control.take_key_frame_wanted());
        assert_eq!(*handed.lock().unwrap(), vec![(true, vec![1]), (false, vec![2]), (true, vec![4])]);
    }

    #[test]
    fn a_stream_preview_the_host_is_not_taking_asks_for_a_key_frame_at_most_every_5_s() {
        // The host's stdout stalls, every frame offered is refused.
        let control = SourceControl::default();
        let mut preview = StreamPreview::on(Box::new(|_| false), &control);
        // The ask on turning it on is at once.
        assert!(control.take_key_frame_wanted());
        let t = Instant::now();
        let ms = |v: u64| t + Duration::from_millis(v);
        let key = || PreviewFrame { codec: VideoCodec::H264, key: true, t_ms: 0.0, data: vec![1] };
        // The first refusal asks.
        preview.hand(key(), &control, ms(100));
        assert!(control.take_key_frame_wanted());
        // Each key frame refused in the next 5 s asks for nothing more: ten at 500 ms apart.
        for n in 1..10 {
            preview.hand(key(), &control, ms(100 + n * 500));
            assert!(!control.take_key_frame_wanted(), "at {} ms", 100 + n * 500);
        }
        // From 5 s after the last ask, one ask again, then quiet again.
        preview.hand(key(), &control, ms(5100));
        assert!(control.take_key_frame_wanted());
        preview.hand(key(), &control, ms(5600));
        assert!(!control.take_key_frame_wanted());
        // Turned on again: the ask is at once, whatever the time.
        let _preview = StreamPreview::on(Box::new(|_| false), &control);
        assert!(control.take_key_frame_wanted());
    }

    #[test]
    fn rtp_timestamps_never_go_back() {
        // The transport's own rule, behind the pipeline's.
        let t = Instant::now() + Duration::from_secs(10);
        let ms = |v: u64| t + Duration::from_millis(v);
        let mut clock = RtpClock::new(u32::MAX - 1000);
        assert_eq!(clock.at(t), u32::MAX - 1000);
        // 10 ms is 900 ticks, wrapping past u32::MAX.
        assert_eq!(clock.at(ms(10)), (u32::MAX - 1000).wrapping_add(900));
        // A capture time before the last, the same one, one before the first: one tick each.
        assert_eq!(clock.at(ms(4)), (u32::MAX - 1000).wrapping_add(901));
        assert_eq!(clock.at(ms(4)), (u32::MAX - 1000).wrapping_add(902));
        assert_eq!(clock.at(t - Duration::from_millis(5)), (u32::MAX - 1000).wrapping_add(903));
        // Later again: from the capture time as before.
        assert_eq!(clock.at(ms(20)), (u32::MAX - 1000).wrapping_add(1800));
    }

    #[test]
    fn the_sustain_rate_reaches_str0m_once_per_change_and_never_over_the_maximum() {
        // Nothing asked, nothing handed over (the open set the zero minimum).
        let mut sustain = Sustain::default();
        assert_eq!(sustain.changed(0, 8_000_000), None);
        // A change is handed over once.
        assert_eq!(sustain.changed(2_073_600, 8_000_000), Some(Bitrate::bps(2_073_600)));
        assert_eq!(sustain.changed(2_073_600, 8_000_000), None);
        // Never over the share's maximum.
        assert_eq!(sustain.changed(4_665_600, 3_000_000), Some(Bitrate::bps(3_000_000)));
        assert_eq!(minimum(4_665_600, 3_000_000), Bitrate::bps(3_000_000));
        // Back on the top rung: zero again, once.
        assert_eq!(sustain.changed(0, 8_000_000), Some(Bitrate::ZERO));
        assert_eq!(sustain.changed(0, 8_000_000), None);
        assert_eq!(minimum(0, 8_000_000), MIN_BITRATE);
    }

    #[test]
    fn the_estimator_looks_for_a_shares_own_limit_only_while_nothing_else_sends_video() {
        let share = Bounds { cap: 1_700_000, limit: 10_000_000, alone: true };
        assert_eq!(share.ceiling(false), 10_000_000);
        assert_eq!(share.ceiling(true), 1_700_000, "paused");
        assert_eq!(Bounds { alone: false, ..share }.ceiling(false), 1_700_000);
        assert_eq!(Bounds::at(8_000_000).ceiling(false), 8_000_000);
    }

    #[test]
    fn targets() {
        assert_eq!(target(10_000_000, 8_000_000), 8_000_000);
        assert_eq!(target(1_500_000, 8_000_000), 1_350_000);
        assert_eq!(target(u64::MAX, 8_000_000), 8_000_000);
    }

    #[test]
    fn the_statistics_serialize_the_same_whatever_they_say_of_the_encoder() {
        let without = Stats { codec: "H264", frames_sent: 30, ..Stats::default() };
        let with = Stats { encoder: Some("an encoder"), hardware: Some(true), layers: Some(2), ..without.clone() };
        assert_eq!(serde_json::to_string(&with).unwrap(), serde_json::to_string(&without).unwrap());
    }

    #[test]
    fn a_source_gone_from_its_channel_has_ended() {
        assert!(matches!(next_frame(None), Ok(None)));
        let (sink, frames, _) = frame_channel(2);
        assert!(matches!(next_frame(Some(&frames)), Ok(None)));
        sink.push(EncodedFrame { data: vec![1], key: true, capture_time: Instant::now(), stream: 0, layer: 0 }).unwrap();
        // A source thread that panicked drops its sink like one that returned.
        let source = std::thread::spawn(move || {
            let _sink = sink;
            panic!("a source that panics");
        });
        assert!(source.join().is_err());
        assert_eq!(next_frame(Some(&frames)).map(|f| f.map(|f| f.data)), Ok(Some(vec![1])));
        assert_eq!(next_frame(Some(&frames)).map(|f| f.is_some()), Err("source: ended".into()));
    }

    #[test]
    fn bitrates_above_the_ceiling_are_refused() {
        let mut huge = params();
        huge.video.start_bitrate = u64::MAX;
        assert!(Engine::open(huge).is_err());
        let (mut engine, _, events) = Engine::open(params()).unwrap();
        assert!(engine.set_max_bitrate(u64::MAX).is_err());
        assert!(engine.set_max_bitrate(params::MAX_BITRATE).is_ok());
        assert!(engine.drop_media_packets(u64::MAX).is_ok());
        assert!(engine.drop_media_packets(u64::MAX).is_ok());
        // The transport thread took all of that without a panic.
        engine.close();
        assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
    }

    /// E2EE for the stream keyed "s", whose binding the audio's is made from.
    pub(crate) fn stream_e2ee() -> E2eeParams {
        E2eeParams { format: 1, epoch: 0, key: [7; KEY_LEN], kid: 1, counter: 0, source: SourceBinding { tag: 3, stream_key: Some("s".into()) } }
    }

    /// A key frame (SPS, PPS, IDR) and three delta frames of H264, looping, 60 a second. Each slice
    /// header parses (first_mb_in_slice, slice_type and the PPS id 0 each), as frame encryption needs.
    fn looping_h264() -> FileSource {
        let mut file = Vec::new();
        for (n, nal) in [&[0x67u8, 0x42, 0xc0, 0x34][..], &[0x68, 0xce, 0x3c, 0x80], &[0x65, 0xe0, 1, 2, 3], &[0x41, 0xe0, 1], &[0x41, 0xe0, 2], &[0x41, 0xe0, 3]]
            .into_iter()
            .enumerate()
        {
            file.extend_from_slice(if n < 3 { &[0, 0, 0, 1][..] } else { &[0, 0, 1][..] });
            file.extend_from_slice(nal);
        }
        FileSource::from_annex_b(&file, 60).unwrap()
    }

    /// Made-up audio packets, 50 a second, each its number, captured when due. After `packets`
    /// of them it fails with `failure`, or ends without one; without `packets` it goes on.
    struct Counting {
        packets: Option<u32>,
        failure: Option<&'static str>,
    }

    impl Counting {
        fn endless() -> Box<Self> {
            Box::new(Counting { packets: None, failure: None })
        }
    }

    impl AudioSource for Counting {
        fn run(&mut self, mut sink: crate::audio::AudioFrameSink, control: &AudioControl) {
            let start = Instant::now();
            for n in 0..self.packets.unwrap_or(u32::MAX) {
                let at = start + Duration::from_millis(20) * n;
                while Instant::now() < at {
                    if control.stopped() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                let frame = EncodedAudioFrame { data: n.to_be_bytes().to_vec(), capture_time: at, samples: 960, silence: false, discontinuity: false, audio_level: None };
                if control.stopped() || sink.push(frame) == Err(crate::PushError::Closed) {
                    return;
                }
            }
            if let Some(failure) = self.failure {
                control.fail(failure);
            }
        }
    }

    /// Audio packets each unlike every other, pushed 20 ms apart on their capture times from the
    /// start: the `n`th sent is `packets[n]`, so a receiver can tell which it got, and which went
    /// missing on the way.
    pub(crate) struct Numbered {
        pub(crate) packets: Vec<Vec<u8>>,
    }

    impl Numbered {
        /// `count` packets: Opus with the `audio` feature, the packet's number without it.
        pub(crate) fn new(count: usize) -> Self {
            #[cfg(feature = "audio")]
            let packets = audio_packets(count);
            #[cfg(not(feature = "audio"))]
            let packets = (0..count as u32).map(|n| n.to_be_bytes().to_vec()).collect();
            Numbered { packets }
        }

        /// Which packet `plain` is.
        pub(crate) fn number_of(&self, plain: &[u8]) -> Option<usize> {
            self.packets.iter().position(|p| p == plain)
        }
    }

    impl AudioSource for Numbered {
        fn run(&mut self, mut sink: crate::audio::AudioFrameSink, control: &AudioControl) {
            let start = Instant::now();
            for (n, data) in self.packets.iter().enumerate() {
                let at = start + Duration::from_millis(20) * n as u32;
                while Instant::now() < at {
                    if control.stopped() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                let frame = EncodedAudioFrame { data: data.clone(), capture_time: at, samples: 960, silence: false, discontinuity: false, audio_level: None };
                if control.stopped() || sink.push(frame) == Err(crate::PushError::Closed) {
                    return;
                }
            }
        }
    }

    /// Whether the audio packets that came, `numbers` saying which of the source's each is, are one
    /// timeline the engine kept, and how many went missing between the first and the last that
    /// came. A packet lost between the
    /// engine and the test's socket (a loaded machine drops UDP on loopback too) is a gap in the
    /// numbers and the same gap in the sequence numbers. The engine itself never skips a sequence
    /// number, and after a packet it dropped it marks the next and steps its timestamp by the
    /// capture time. So for every packet that came, against the first that came: the sequence
    /// number moved by as many packets as the source made in between, the timestamp by 960 for
    /// each, and only the source's first packet is marked.
    fn one_audio_timeline(numbers: &[usize], audio: &[Packet], ssrc: u32) -> Result<usize, String> {
        let (Some(&n0), Some(first)) = (numbers.first(), audio.first()) else {
            return Err("no audio".into());
        };
        if numbers.len() != audio.len() || numbers.windows(2).any(|n| n[1] <= n[0]) {
            return Err(format!("the packets came out of order: {numbers:?}"));
        }
        for (&n, packet) in numbers.iter().zip(audio) {
            let k = n - n0;
            let expected = (ssrc, first.seq.wrapping_add(k as u16), first.timestamp.wrapping_add(960 * k as u32), n == 0);
            if (packet.ssrc, packet.seq, packet.timestamp, packet.marker) != expected {
                return Err(format!("packet {n}, the first that came {n0}: {packet:?}, expected (ssrc, seq, timestamp, marker) {expected:?}"));
            }
        }
        Ok(numbers[numbers.len() - 1] - n0 + 1 - numbers.len())
    }

    #[test]
    fn the_audio_timeline_takes_loss_on_the_wire_and_nothing_the_engine_did_silently() {
        let packet = |seq: u16, timestamp: u32, marker: bool| Packet { pt: 111, ssrc: 9, mid: None, seq, timestamp, marker, payload: vec![] };
        // Ten packets from the source's first, as the engine sends them.
        let all: Vec<Packet> = (0..10u16).map(|n| packet(65530u16.wrapping_add(n), (u32::MAX - 1919).wrapping_add(960 * u32::from(n)), n == 0)).collect();
        let numbers: Vec<usize> = (0..10).collect();
        assert_eq!(one_audio_timeline(&numbers, &all, 9), Ok(0));
        // Lost on the wire: the first, one in the middle (after the sequence's wrap), the first and
        // two in the middle, the last two. Counted are the ones between the first and the last
        // that came.
        for (lost, between) in [(vec![0], 0), (vec![6], 1), (vec![0, 3, 4], 2), (vec![8, 9], 0)] {
            let (n, a): (Vec<usize>, Vec<Packet>) = numbers.iter().zip(&all).filter(|(n, _)| !lost.contains(n)).map(|(n, p)| (*n, p.clone())).unzip();
            assert_eq!(one_audio_timeline(&n, &a, 9), Ok(between), "{lost:?}");
        }
        // What the engine must never do: a packet it dropped and the next not marked, or the
        // sequence numbers closed over it (both are its own drop: the source's number skips, the
        // sequence does not); a timestamp re-based without a drop; a marker later on; the first
        // without one.
        let mut silent_drop = all.clone();
        silent_drop.remove(5);
        for p in &mut silent_drop[5..] {
            p.seq = p.seq.wrapping_sub(1);
        }
        let skipped: Vec<usize> = (0..10).filter(|n| *n != 5).collect();
        assert!(one_audio_timeline(&skipped, &silent_drop, 9).is_err());
        let mut marked_drop = silent_drop.clone();
        marked_drop[5].marker = true;
        assert!(one_audio_timeline(&skipped, &marked_drop, 9).is_err());
        let mut rebased = all.clone();
        for p in &mut rebased[4..] {
            p.timestamp = p.timestamp.wrapping_add(17);
        }
        assert!(one_audio_timeline(&numbers, &rebased, 9).is_err());
        let mut marked = all.clone();
        marked[7].marker = true;
        assert!(one_audio_timeline(&numbers, &marked, 9).is_err());
        let mut unmarked = all.clone();
        unmarked[0].marker = false;
        assert!(one_audio_timeline(&numbers, &unmarked, 9).is_err());
        let mut other = all.clone();
        other[2].ssrc = 10;
        assert!(one_audio_timeline(&numbers, &other, 9).is_err());
        assert!(one_audio_timeline(&[3, 2], &all[..2], 9).is_err());
    }

    /// The audio of the loopback tests: the test tone with the `audio` feature, without it the
    /// counting packets.
    fn audio_source() -> Box<dyn AudioSource> {
        #[cfg(feature = "audio")]
        return Box::new(crate::audio::ToneAudioSource::new(Instant::now()));
        #[cfg(not(feature = "audio"))]
        return Counting::endless();
    }

    /// Audio packets: Opus from libopus.
    #[cfg(feature = "audio")]
    fn audio_packets(count: usize) -> Vec<Vec<u8>> {
        let mut encoder = crate::audio::opus::OpusEncoder::new(128_000, 960, 5).unwrap();
        (0..count)
            .map(|n| {
                let pcm: Vec<f32> = (0..960 * 2).map(|i| ((n * 960 + i / 2) as f32 * 0.13).sin() * 0.3).collect();
                encoder.encode(&pcm).unwrap()
            })
            .collect()
    }

    /// Audio packets: made-up bytes, without libopus.
    #[cfg(not(feature = "audio"))]
    fn audio_packets(count: usize) -> Vec<Vec<u8>> {
        (0..count).map(|n| vec![0xfc, n as u8, 1, 2, 3]).collect()
    }

    /// Checks an audio packet in the clear: Opus of 20 ms with the `audio` feature, a counting
    /// packet without it.
    #[derive(Default)]
    struct AudioCheck {
        #[cfg(feature = "audio")]
        decoder: Option<crate::audio::opus::OpusDecoder>,
    }

    impl AudioCheck {
        fn check(&mut self, plain: &[u8]) {
            #[cfg(feature = "audio")]
            assert_eq!(self.decoder.get_or_insert_with(crate::audio::opus::OpusDecoder::new).decode(plain).unwrap().len(), 960 * 2);
            #[cfg(not(feature = "audio"))]
            assert_eq!(plain.len(), 4);
        }
    }

    /// One media packet as the loopback node received it.
    #[derive(Clone, Debug)]
    pub(crate) struct Packet {
        pub(crate) pt: u8,
        pub(crate) ssrc: u32,
        pub(crate) mid: Option<String>,
        pub(crate) seq: u16,
        pub(crate) timestamp: u32,
        pub(crate) marker: bool,
        pub(crate) payload: Vec<u8>,
    }

    fn packet_of(packet: &RtpPacket) -> Packet {
        Packet {
            pt: *packet.header.payload_type,
            ssrc: *packet.header.ssrc,
            mid: packet.header.ext_vals.mid.map(|mid| mid.to_string()),
            seq: packet.header.sequence_number,
            timestamp: packet.header.timestamp,
            marker: packet.header.marker,
            payload: packet.payload.to_vec(),
        }
    }

    /// An engine opened with `params` toward a loopback node of its router, the node running and
    /// handing over its packets of payload types `pts`.
    pub(crate) struct Session {
        pub(crate) engine: Engine,
        pub(crate) opened: Opened,
        pub(crate) events: Receiver<Event>,
        pub(crate) packets: Receiver<Packet>,
        pub(crate) stop: Arc<AtomicBool>,
        pub(crate) node: JoinHandle<()>,
    }

    impl Session {
        pub(crate) fn open(mut params: OpenParams, pts: &'static [u8]) -> Session {
            let (mut node, socket, transport) = loopback_node(&params.router_rtp_capabilities);
            params.transport = transport;
            let (engine, opened, events) = Engine::open(params).unwrap();
            let fingerprint = opened.dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
            let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
            {
                let mut api = node.direct_api();
                api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
                api.start_dtls(false).unwrap();
            }
            let stop = Arc::new(AtomicBool::new(false));
            let (packets_tx, packets) = mpsc::channel();
            let node = {
                let stop = stop.clone();
                std::thread::spawn(move || run_loopback_node(node, socket, &stop, pts, packets_tx, packet_of))
            };
            Session { engine, opened, events, packets, stop, node }
        }

        pub(crate) fn next(&self) -> Packet {
            self.packets.recv_timeout(Duration::from_secs(5)).expect("a media packet")
        }

        /// Packets until at least `video` of video and `audio` of audio (Opus at 111) came, within
        /// 5 s.
        fn collect(&self, video: usize, audio: usize) -> (Vec<Packet>, Vec<Packet>) {
            let deadline = Instant::now() + Duration::from_secs(5);
            let (mut v, mut a) = (Vec::new(), Vec::new());
            while v.len() < video || a.len() < audio {
                assert!(Instant::now() < deadline, "{} of {video} video and {} of {audio} audio packets in 5 s", v.len(), a.len());
                let packet = self.next();
                if packet.pt == 111 { a.push(packet) } else { v.push(packet) }
            }
            (v, a)
        }

        /// The next statistics that `wanted` takes, within 3 s.
        fn stats(&self, wanted: impl Fn(&Stats) -> bool) -> Stats {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Event::Stats(stats)) if wanted(&stats) => break stats,
                    Ok(Event::Closed(reason)) => panic!("closed: {reason:?}"),
                    Ok(_) => {}
                    Err(error) => panic!("no such statistics: {error}"),
                }
            }
        }

        /// Stops the node and closes the engine: the events left.
        pub(crate) fn close(mut self) -> Vec<Event> {
            self.stop.store(true, Ordering::Relaxed);
            self.node.join().unwrap();
            self.engine.close();
            self.events.try_iter().collect()
        }
    }

    #[test]
    fn audio_rtp_timestamps_step_by_samples_and_after_a_break_by_capture_time() {
        let t = Instant::now() + Duration::from_secs(10);
        let ms = |v: u64| t + Duration::from_millis(v);
        let base = u32::MAX - 1000;
        let mut clock = AudioRtpClock::new(base);
        // The first is marked.
        assert_eq!(clock.stamp(t, 960, false), (base, true));
        // Then 960 a frame, whatever the capture times say (drift, jitter), wrapping.
        assert_eq!(clock.stamp(ms(21), 960, false), (base.wrapping_add(960), false));
        assert_eq!(clock.stamp(ms(39), 960, false), (base.wrapping_add(1920), false));
        // A new timeline: by the capture time since the frame sent last, 500 ms, marked.
        assert_eq!(clock.stamp(ms(539), 960, true), (base.wrapping_add(1920 + 24_000), true));
        assert_eq!(clock.stamp(ms(559), 960, false), (base.wrapping_add(1920 + 24_960), false));
        // Frames dropped after the last sent (encryption): 60 ms on, to the nearest tick, marked.
        clock.dropped();
        let after = t + Duration::from_micros(619_010);
        assert_eq!(clock.stamp(after, 960, false), (base.wrapping_add(1920 + 24_960 + 2_880), true));
        assert_eq!(clock.stamp(after + Duration::from_millis(20), 960, false), (base.wrapping_add(1920 + 24_960 + 3_840), false));
        // A new timeline that went back in time: never back into the frame before.
        assert_eq!(clock.stamp(ms(100), 480, true), (base.wrapping_add(1920 + 24_960 + 4_800), true));
        // 10 ms frames step by 480.
        assert_eq!(clock.stamp(ms(110), 480, false), (base.wrapping_add(1920 + 24_960 + 5_280), false));
    }

    #[test]
    fn one_encryptor_seals_video_and_opus_interleaved_and_one_decryptor_opens_both() {
        let e2ee = E2eeParams { epoch: 3, key: [9; KEY_LEN], kid: 7, counter: 100, source: SourceBinding { tag: 3, stream_key: Some("1:2:abc".into()) }, ..stream_e2ee() };
        let mut encryption = Encryption::new(&e2ee).unwrap();
        // Without the audio's binding nothing is sealed, so nothing goes in the clear.
        assert!(encryption.seal_audio(&[1, 2, 3]).is_none());
        encryption.audio = Some(e2ee.source.to_stream_audio().unwrap());
        let mut decryptor = pylon_e2ee::Decryptor::new(1024);
        decryptor.set_key(pylon_e2ee::Format::from_id(1).unwrap(), 3, &[9; KEY_LEN]);
        let video = pylon_e2ee::Source::stream("1:2:abc").unwrap();
        let audio = pylon_e2ee::Source::stream_audio("1:2:abc").unwrap();

        // As the transport thread sends them: 60 video frames and 50 Opus packets a second.
        let mut opus = audio_packets(50).into_iter();
        let mut counters = Vec::new();
        let mut sealed_audio = Vec::new();
        for n in 0..110u32 {
            let (sealed, codec, binding, plain) = if n % 11 < 6 {
                // A slice whose header parses: ue(0) three times.
                let frame = [&[0u8, 0, 0, 1, 0x41, 0xe0, 0x80 | n as u8][..], &[0x55; 40]].concat();
                (encryption.seal_video(Codec::H264, &frame).unwrap(), Codec::H264, &video, frame)
            } else {
                let packet = opus.next().unwrap();
                let sealed = encryption.seal_audio(&packet).unwrap().unwrap();
                sealed_audio.push(sealed.clone());
                (sealed, Codec::Opus, &audio, packet)
            };
            let (opened, info) = decryptor.decrypt_with_info(codec, binding, &sealed).unwrap();
            assert_eq!(opened, plain);
            counters.push(info.unwrap().counter);
        }
        // One counter across both: never a nonce twice.
        assert_eq!(counters, (100..210).collect::<Vec<u32>>());
        // A packet sealed as audio does not open as the video, nor as another stream's audio.
        let mut fresh = pylon_e2ee::Decryptor::new(1024);
        fresh.set_key(pylon_e2ee::Format::from_id(1).unwrap(), 3, &[9; KEY_LEN]);
        assert_eq!(fresh.decrypt(Codec::Opus, &video, &sealed_audio[0]), Err(FrameError::Auth));
        assert_eq!(fresh.decrypt(Codec::Opus, &pylon_e2ee::Source::stream_audio("other").unwrap(), &sealed_audio[0]), Err(FrameError::Auth));
        // Arriving out of order across the two streams is within the window.
        assert!(fresh.decrypt(Codec::Opus, &audio, &sealed_audio[49]).is_ok());
        assert!(fresh.decrypt(Codec::Opus, &audio, &sealed_audio[0]).is_ok());
        assert_eq!(fresh.decrypt(Codec::Opus, &audio, &sealed_audio[0]), Err(FrameError::Replay));
    }

    #[test]
    fn an_audio_report_does_not_change_videos_loss_nacks_or_plis() {
        let control = AudioControl::new(128_000, 20);
        let mut stats = Stats::default();
        let report = |mid: &str, loss: f32, nacks: u64, plis: u64| MediaEgressStats {
            mid: mid.into(),
            rid: None,
            bytes: 0,
            packets: 0,
            firs: 1,
            plis,
            nacks,
            rtt: Some(Duration::from_millis(30)),
            loss: Some(loss),
            timestamp: Instant::now(),
            remote: None,
        };
        // The audio's report: the encoder's protection follows it, video's counters do not.
        egress_stats(&report("a0", 0.08, 5, 3), "1".into(), Some(&control), &mut stats);
        assert_eq!((stats.loss_fraction, stats.nacks, stats.plis, stats.firs, stats.rtt_ms), (None, 0, 0, 0, None));
        assert_eq!(control.loss_perc(), 8);
        // The video's: its counters, not the audio's protection.
        egress_stats(&report("1", 0.01, 2, 1), "1".into(), Some(&control), &mut stats);
        assert_eq!((stats.loss_fraction, stats.nacks, stats.plis, stats.firs, stats.rtt_ms), (Some(0.01), 2, 1, 1, Some(30.0)));
        assert_eq!(control.loss_perc(), 8);
        // A stream ended by a codec change, and audio after the audio ended: nothing.
        egress_stats(&report("0", 0.5, 9, 9), "1".into(), Some(&control), &mut stats);
        egress_stats(&report("a0", 0.5, 9, 9), "1".into(), None, &mut stats);
        assert_eq!((stats.loss_fraction, stats.nacks, stats.plis), (Some(0.01), 2, 1));
        assert_eq!(control.loss_perc(), 8);
    }

    fn audio_wire(bitrate: u32, ptime_ms: u8) -> AudioWire {
        AudioWire::from_router_capabilities(&wire::tests::with_opus(params().router_rtp_capabilities), bitrate, ptime_ms).unwrap()
    }

    #[test]
    fn the_estimator_sustains_the_audios_reserve_beside_what_was_asked_and_may_grow_by_it() {
        let bps = Bitrate::bps;
        let (a20, a10) = (audio_wire(128_000, 20), audio_wire(128_000, 10));
        // Nothing asked: no floor, with or without the audio. The ceiling carries the reserve.
        assert_eq!(estimator_bitrates(0, 8_000_000, None), (MIN_BITRATE, bps(8_000_000)));
        assert_eq!(estimator_bitrates(0, 8_000_000, Some(&a20)), (MIN_BITRATE, bps(8_161_200)));
        assert_eq!(estimator_bitrates(0, 8_000_000, Some(&a10)), (MIN_BITRATE, bps(8_194_400)));
        // A sustain asked: the video's rate, and the reserve on top while the audio is on.
        assert_eq!(estimator_bitrates(2_073_600, 8_000_000, None), (bps(2_073_600), bps(8_000_000)));
        assert_eq!(estimator_bitrates(2_073_600, 8_000_000, Some(&a20)), (bps(2_234_800), bps(8_161_200)));
        assert_eq!(estimator_bitrates(2_073_600, 8_000_000, Some(&a10)), (bps(2_268_000), bps(8_194_400)));
        // Never over the video's maximum, so never over the ceiling.
        assert_eq!(estimator_bitrates(4_665_600, 3_000_000, None), (bps(3_000_000), bps(3_000_000)));
        assert_eq!(estimator_bitrates(4_665_600, 3_000_000, Some(&a20)), (bps(3_161_200), bps(3_161_200)));
        assert_eq!(estimator_bitrates(4_665_600, 3_000_000, Some(&a10)), (bps(3_194_400), bps(3_194_400)));
        // The largest maximum a host may set leaves room for the largest reserve.
        assert_eq!(estimator_bitrates(0, params::MAX_BITRATE, Some(&audio_wire(510_000, 10))).1, bps(params::MAX_BITRATE + 576_400));
    }

    #[test]
    fn with_the_audio_the_step_up_needs_as_much_over_what_is_sustained_as_without() {
        let max = 8_000_000;
        // Rooms of size steps up: 540p to 720p in AV1 at 15 fps and in H264 at 30, 720p to 1080p
        // in H264 at 60.
        for room in [345_600u64, 1_036_800, 4_665_600] {
            for audio in [None, Some(audio_wire(128_000, 20)), Some(audio_wire(128_000, 10))] {
                let reserve = audio_reserve(audio.as_ref());
                let sustained = estimator_bitrates(room, max, audio.as_ref()).0.as_u64();
                // The least estimate whose target for the video reaches the room.
                let needed = reserve + (10 * room).div_ceil(9);
                assert!(target(needed - reserve, max) >= room && target(needed - 1 - reserve, max) < room);
                // What the estimate must grow by over what is sent is the video's own, audio or
                // not, so the estimator (which grows to 1.5 times what it sees acknowledged)
                // reaches every step up it reaches without the audio.
                assert_eq!(needed - sustained, (10 * room).div_ceil(9) - room, "{room} {reserve}");
                assert!(needed as f64 / sustained as f64 <= 10.0 / 9.0 + 1e-6);
            }
        }
    }

    #[test]
    fn the_audio_takes_its_bitrate_and_83_bytes_a_packet_from_the_videos_target() {
        assert_eq!(audio_reserve(None), 0);
        assert_eq!(audio_reserve(Some(&audio_wire(128_000, 20))), 161_200);
        // Twice the packets with 10 ms frames.
        assert_eq!(audio_reserve(Some(&audio_wire(128_000, 10))), 194_400);
        assert_eq!(audio_reserve(Some(&audio_wire(32_000, 20))), 65_200);
        let audio = audio_wire(128_000, 20);
        assert_eq!(target(1_500_000u64.saturating_sub(audio_reserve(Some(&audio))), 8_000_000), 1_204_920);
        assert_eq!(target(100_000u64.saturating_sub(audio_reserve(Some(&audio))), 8_000_000), 0);
    }

    /// A file source that asks the transport to sustain a rate.
    struct Sustaining(FileSource, u64);

    impl Source for Sustaining {
        fn run(&mut self, sink: crate::FrameSink, control: &SourceControl) {
            control.set_sustain_bitrate(self.1);
            self.0.run(sink, control);
        }
    }

    #[test]
    fn the_sustained_rate_carries_the_audios_reserve_until_the_audio_ends() {
        let mut asked = params();
        asked.router_rtp_capabilities = wire::tests::with_opus(router_with_high());
        asked.audio = Some(AudioParams { bitrate: 128_000, ptime_ms: 10 });
        let mut session = Session::open(asked, &[100, 111]);
        session.engine.start(Box::new(Sustaining(looping_h264(), 1_000_000))).unwrap();
        session.engine.start_audio(audio_source()).unwrap();
        session.collect(1, 5);
        let stats = session.stats(|s| s.sustain_bitrate_bps > 0);
        assert_eq!(stats.sustain_bitrate_bps, 1_194_400);
        session.engine.fail_audio("test: audio ended").unwrap();
        let stats = session.stats(|s| s.audio.is_none());
        assert_eq!(stats.sustain_bitrate_bps, 1_000_000);
        session.close();
    }

    #[test]
    fn open_with_audio_gives_its_parameters_with_the_session_cname() {
        let mut asked = params();
        asked.router_rtp_capabilities = wire::tests::with_opus(asked.router_rtp_capabilities);
        asked.audio = Some(AudioParams { bitrate: 96_000, ptime_ms: 10 });
        let (mut engine, opened, events) = Engine::open(asked.clone()).unwrap();
        assert_eq!(opened.audio_error, None);
        let audio = opened.audio_rtp_parameters.as_ref().expect("audio parameters");
        let cname = &opened.rtp_parameters["rtcp"]["cname"];
        assert!(cname.as_str().is_some_and(|c| c.len() == 20 && c.bytes().all(|b| b.is_ascii_alphanumeric())), "{cname}");
        assert_eq!(&audio["rtcp"]["cname"], cname);
        assert_eq!(audio["mid"], "a0");
        assert_eq!(audio["codecs"].as_array().unwrap().len(), 1);
        assert_eq!(audio["codecs"][0]["payloadType"], 111);
        assert_eq!(audio["codecs"][0]["parameters"]["maxaveragebitrate"], 96_000);
        assert_eq!(audio["codecs"][0]["parameters"]["ptime"], 10);
        assert_eq!(audio["codecs"][0]["rtcpFeedback"], json!([{ "type": "transport-cc", "parameter": "" }]));
        let video = &opened.rtp_parameters["encodings"][0];
        let ssrc = audio["encodings"][0]["ssrc"].as_u64().unwrap();
        assert!(ssrc != 0 && Some(ssrc) != video["ssrc"].as_u64() && Some(ssrc) != video["rtx"]["ssrc"].as_u64());
        // Every codec change keeps the session's CNAME.
        for mid in ["1", "2"] {
            let rtp = engine.set_codec(VideoCodec::H264).unwrap();
            assert_eq!(rtp["mid"], mid);
            assert_eq!(&rtp["rtcp"]["cname"], cname);
        }
        assert!(engine.start_audio(Counting::endless()).is_ok());
        assert_eq!(engine.start_audio(Counting::endless()), Err(Error::InvalidState("audio already started")));
        engine.close();
        assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
        // Each session its own.
        let (_other, again, _) = Engine::open(asked).unwrap();
        assert_ne!(&again.rtp_parameters["rtcp"]["cname"], cname);
    }

    #[test]
    fn audio_that_cannot_be_sent_is_an_audio_error_and_the_video_opens() {
        let opus = wire::tests::with_opus(params().router_rtp_capabilities);
        let asked = |caps: &Value, audio: AudioParams, e2ee: Option<E2eeParams>| OpenParams {
            router_rtp_capabilities: caps.clone(),
            e2ee,
            audio: Some(audio),
            ..params()
        };
        let mut apart = opus.clone();
        for e in apart["headerExtensions"].as_array_mut().unwrap() {
            if e["kind"] == "audio" && e["uri"].as_str().is_some_and(|u| u.contains("transport-wide-cc")) {
                e["preferredId"] = json!(12);
            }
        }
        let webcam = E2eeParams { source: SourceBinding { tag: 2, stream_key: None }, ..stream_e2ee() };
        let cases = [
            (asked(&params().router_rtp_capabilities, AudioParams::default(), None), "48 kHz stereo Opus"),
            (asked(&opus, AudioParams { bitrate: 8_000, ptime_ms: 20 }, None), "bitrate"),
            (asked(&opus, AudioParams { bitrate: 128_000, ptime_ms: 40 }, None), "ptime"),
            (asked(&opus, AudioParams::default(), Some(webcam)), "source tag 2"),
            (asked(&apart, AudioParams::default(), None), "transport-wide-cc"),
        ];
        for (asked, why) in cases {
            let (mut engine, opened, events) = Engine::open(asked).unwrap();
            assert!(opened.audio_error.as_deref().is_some_and(|e| e.contains(why)), "{why}: {:?}", opened.audio_error);
            assert_eq!(opened.audio_rtp_parameters, None);
            assert!(opened.rtp_parameters["encodings"][0]["ssrc"].as_u64().is_some());
            assert_eq!(engine.start_audio(Counting::endless()), Err(Error::InvalidState("opened without audio")));
            engine.close();
            assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
        }
        // Not asked for: neither.
        let (_engine, opened, _) = Engine::open(params()).unwrap();
        assert_eq!((opened.audio_rtp_parameters, opened.audio_error), (None, None));
    }

    #[test]
    fn audio_goes_on_the_same_connection_sealed_as_stream_audio_and_through_a_codec_change() {
        let mut asked = params();
        asked.router_rtp_capabilities = wire::tests::with_opus(router_with_high());
        asked.video.codec = VideoCodec::H264High;
        asked.e2ee = Some(stream_e2ee());
        asked.audio = Some(AudioParams::default());
        let mut session = Session::open(asked, &[100, 102, 111]);
        assert_eq!(session.opened.audio_error, None);
        let cname = session.opened.rtp_parameters["rtcp"]["cname"].clone();
        let audio_rtp = session.opened.audio_rtp_parameters.clone().expect("audio parameters");
        assert_eq!(audio_rtp["rtcp"]["cname"], cname);
        let audio_ssrc = audio_rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
        let video_ssrc = session.opened.rtp_parameters["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
        session.engine.start(Box::new(looping_h264())).unwrap();
        // Packets that say which they are, 30 s of them: more than the test takes.
        let source = Numbered::new(1500);
        let sent = Numbered { packets: source.packets.clone() };
        assert_eq!(sent.packets.iter().collect::<std::collections::HashSet<_>>().len(), 1500, "the packets are told apart");
        session.engine.start_audio(Box::new(source)).unwrap();

        // Video on its payload type, audio on Opus's, on the one connection.
        let (video, mut audio) = session.collect(6, 10);
        assert!(video.iter().all(|p| p.pt == 102 && p.ssrc == video_ssrc), "{video:?}");
        assert!(audio.iter().all(|p| p.ssrc == audio_ssrc && p.mid.as_deref().is_none_or(|mid| mid == "a0")), "{audio:?}");
        assert!(audio.iter().any(|p| p.mid.as_deref() == Some("a0")));

        // A codec change: the next stream keeps the session's CNAME, the audio goes on while the
        // node has no video stream to take.
        let rtp = session.engine.set_codec(VideoCodec::H264).unwrap();
        assert_eq!(rtp["rtcp"]["cname"], cname);
        std::thread::sleep(Duration::from_millis(200));
        let between: Vec<Packet> = session.packets.try_iter().filter(|p| p.pt == 111).collect();
        assert!(between.len() >= 5, "{} audio packets in 200 ms", between.len());
        audio.extend(between);
        session.engine.start_stream().unwrap();
        let new_ssrc = rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
        let (video, after) = session.collect(6, 10);
        assert!(video.iter().all(|p| p.pt == 100 && p.ssrc == new_ssrc), "{video:?}");
        audio.extend(after);

        // Sealed as the stream's audio: every packet that came opens, on the counter it shares with
        // the video, and is one the source made.
        let mut decryptor = pylon_e2ee::Decryptor::new(1024);
        decryptor.set_key(pylon_e2ee::Format::from_id(1).unwrap(), 0, &[7; KEY_LEN]);
        let binding = pylon_e2ee::Source::stream_audio("s").unwrap();
        let mut check = AudioCheck::default();
        let mut counters = Vec::new();
        let mut numbers = Vec::new();
        for packet in &audio {
            let (plain, info) = decryptor.decrypt_with_info(Codec::Opus, &binding, &packet.payload).unwrap();
            check.check(&plain);
            counters.push(info.unwrap().counter);
            numbers.push(sent.number_of(&plain).expect("a packet the source made"));
        }

        // One audio timeline through it all, whatever the wire lost.
        if let Err(why) = one_audio_timeline(&numbers, &audio, audio_ssrc) {
            panic!("{why}");
        }
        // Video frames took counters between the audio's.
        assert!(counters.windows(2).all(|c| c[1] > c[0]), "{counters:?}");
        assert!(counters.last().unwrap() - counters[0] > audio.len() as u32);

        // The statistics carry the audio beside the new stream's codec.
        let stats = session.stats(|stats| stats.codec == "H264" && stats.audio.as_ref().is_some_and(|audio| audio.frames_sent >= 20));
        let audio_stats = stats.audio.unwrap();
        assert!(audio_stats.packets_sent >= 20 && audio_stats.bytes_sent > 0 && audio_stats.bitrate_bps > 0, "{audio_stats:?}");
        assert_eq!((audio_stats.frames_dropped_encryption, audio_stats.frames_dropped_capture, audio_stats.silence_frames_sent), (0, 0, 0));
        let events = session.close();
        assert_eq!(events.last(), Some(&Event::Closed(CloseReason::Requested)));
        assert!(!events.iter().any(|e| matches!(e, Event::AudioFailed { .. } | Event::Error { .. })), "{events:?}");
    }

    #[test]
    fn an_audio_source_that_fails_or_ends_ends_the_audio_and_the_video_goes_on() {
        for (failure, message) in [(Some("target process exited"), "target process exited"), (None, "audio source: ended")] {
            let mut asked = params();
            asked.router_rtp_capabilities = wire::tests::with_opus(router_with_high());
            asked.audio = Some(AudioParams::default());
            let mut session = Session::open(asked, &[100, 111]);
            session.engine.start(Box::new(looping_h264())).unwrap();
            session.engine.start_audio(Box::new(Counting { packets: Some(5), failure })).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match session.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Event::AudioFailed { message: why }) => {
                        assert_eq!(why, message);
                        break;
                    }
                    Ok(Event::Closed(reason)) => panic!("closed: {reason:?}"),
                    Ok(_) => {}
                    Err(error) => panic!("the audio did not end: {error}"),
                }
            }
            std::thread::sleep(Duration::from_millis(100));
            let audio_sent = session.packets.try_iter().filter(|p| p.pt == 111).count();
            assert!(audio_sent <= 5, "{audio_sent}");
            // The video goes on alone, and the statistics have no audio.
            let after: Vec<Packet> = (0..12).map(|_| session.next()).collect();
            assert!(after.iter().all(|p| p.pt == 100), "{after:?}");
            assert_eq!(session.stats(|_| true).audio, None);
            let events = session.close();
            assert_eq!(events.last(), Some(&Event::Closed(CloseReason::Requested)));
        }
    }

    #[test]
    fn the_audio_failed_from_outside_ends_as_a_failed_source_and_the_video_goes_on() {
        // Without audio there is nothing to fail.
        let (engine, _, _) = Engine::open(params()).unwrap();
        assert_eq!(engine.fail_audio("test: audio ended"), Err(Error::InvalidState("opened without audio")));
        drop(engine);

        let mut asked = params();
        asked.router_rtp_capabilities = wire::tests::with_opus(router_with_high());
        asked.audio = Some(AudioParams::default());
        let mut session = Session::open(asked, &[100, 111]);
        session.engine.start(Box::new(looping_h264())).unwrap();
        session.engine.start_audio(audio_source()).unwrap();
        let (_, audio) = session.collect(1, 10);
        assert_eq!(audio.len(), 10);
        session.engine.fail_audio("test: audio ended").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match session.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Event::AudioFailed { message }) => {
                    assert_eq!(message, "test: audio ended");
                    break;
                }
                Ok(Event::Closed(reason)) => panic!("closed: {reason:?}"),
                Ok(_) => {}
                Err(error) => panic!("the audio did not end: {error}"),
            }
        }
        // Again, once it has ended: nothing more.
        session.engine.fail_audio("again").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let _ = session.packets.try_iter().count();
        let after: Vec<Packet> = (0..12).map(|_| session.next()).collect();
        assert!(after.iter().all(|p| p.pt == 100), "{after:?}");
        assert_eq!(session.stats(|_| true).audio, None);
        let events = session.close();
        assert!(!events.iter().any(|e| matches!(e, Event::AudioFailed { .. } | Event::Error { .. })), "{events:?}");
        assert_eq!(events.last(), Some(&Event::Closed(CloseReason::Requested)));
    }

    /// The bandwidth estimator of a share alone on its link, in simulated time: str0m's own, its
    /// probes, pacer and padding included, on two transports in memory.
    mod alone {
        use std::{collections::VecDeque, net::SocketAddr};

        use str0m::Candidate;

        use super::*;

        const VIDEO: u32 = 42;
        const LATENCY: Duration = Duration::from_millis(10);
        /// What the link holds back before it drops.
        const LINK_QUEUE: Duration = Duration::from_millis(200);
        const PACKET: usize = 1_100;

        struct Side {
            rtc: Rtc,
            at: SocketAddr,
            due: Instant,
            /// On their way here, in order.
            coming: VecDeque<(Instant, Vec<u8>)>,
        }

        /// The share's transport first, then the one that receives it.
        struct Uplink {
            sides: [Side; 2],
            /// Bits a second from the first to the second, 0 for no limit.
            rate: u64,
            free_at: Instant,
            estimate: Option<u64>,
        }

        impl Uplink {
            fn new(start: u64, now: Instant) -> Uplink {
                let mut sides = [1u8, 2].map(|last| {
                    let builder = Rtc::builder().set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags())).set_rtp_mode(true);
                    let builder = if last == 1 { builder.enable_bwe(Some(Bitrate::bps(start))) } else { builder };
                    Side { rtc: builder.build(now), at: SocketAddr::from(([10, 0, 0, last], 5_000)), due: now, coming: VecDeque::new() }
                });
                for side in 0..2 {
                    let there = &mut sides[1 - side];
                    let (at, fingerprint, creds) = (there.at, there.rtc.direct_api().local_dtls_fingerprint().clone(), there.rtc.direct_api().local_ice_credentials());
                    let here = &mut sides[side];
                    here.rtc.add_local_candidate(Candidate::host(here.at, "udp").unwrap());
                    here.rtc.add_remote_candidate(Candidate::host(at, "udp").unwrap());
                    let mut api = here.rtc.direct_api();
                    api.set_remote_fingerprint(fingerprint);
                    api.set_remote_ice_credentials(creds);
                    api.set_ice_controlling(side == 0);
                    api.start_dtls(side == 0).unwrap();
                    api.declare_media(MID.into(), MediaKind::Video);
                    if side == 0 {
                        api.declare_stream_tx(VIDEO.into(), Some((VIDEO + 1).into()), MID.into(), None);
                    } else {
                        api.expect_stream_rx(VIDEO.into(), Some((VIDEO + 1).into()), MID.into(), None);
                        api.enable_twcc_feedback();
                    }
                }
                Uplink { sides, rate: 0, free_at: now, estimate: None }
            }

            fn poll(&mut self, side: usize, now: Instant) {
                loop {
                    match self.sides[side].rtc.poll_output().unwrap() {
                        Output::Timeout(at) => {
                            self.sides[side].due = at.max(now + Duration::from_micros(50));
                            return;
                        }
                        Output::Transmit(out) => {
                            let mut through = now;
                            if side == 0 && self.rate > 0 {
                                let starts = self.free_at.max(now);
                                if starts - now > LINK_QUEUE {
                                    continue;
                                }
                                through = starts + Duration::from_nanos(out.contents.len() as u64 * 8_000_000_000 / self.rate);
                                self.free_at = through;
                            }
                            self.sides[1 - side].coming.push_back((through + LATENCY, out.contents.to_vec()));
                        }
                        Output::Event(str0m::Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. })) => self.estimate = Some(estimate.as_u64()),
                        Output::Event(_) => {}
                    }
                }
            }

            /// Whatever is due before `until`, in its order.
            fn run(&mut self, until: Instant) {
                loop {
                    let next = |side: &Side| side.coming.front().map_or(side.due, |(at, _)| side.due.min(*at));
                    let side = usize::from(next(&self.sides[1]) < next(&self.sides[0]));
                    let now = next(&self.sides[side]);
                    if now >= until {
                        return;
                    }
                    let source = self.sides[1 - side].at;
                    let here = &mut self.sides[side];
                    match here.coming.pop_front_if(|(at, _)| *at <= now) {
                        Some((_, data)) => {
                            let receive = Receive { proto: Protocol::Udp, source, destination: here.at, contents: data[..].try_into().unwrap() };
                            here.rtc.handle_input(Input::Receive(now, receive)).unwrap();
                        }
                        None => here.rtc.handle_input(Input::Timeout(now)).unwrap(),
                    }
                    self.poll(side, now);
                }
            }
        }

        /// A share whose picture needs `bps`, steadily, on a link of `narrow` for half a minute and
        /// then on a free one: its estimate a minute later. Its cap follows that estimate once a
        /// second, down at once and up to the least of the last three, as the only sender's does.
        fn a_minute_after_the_link_is_free(narrow: u64, bps: u64) -> u64 {
            let start = Instant::now();
            let mut link = Uplink::new(narrow, start);
            let mut now = start;
            while !link.sides.iter().all(|side| side.rtc.is_connected()) {
                now += Duration::from_millis(10);
                link.run(now);
                assert!(now - start < Duration::from_secs(10), "not connected");
            }
            let (begun, mut seq) = (now, 1_000u64);
            let mut estimates = VecDeque::from([narrow; 3]);
            for frame in 0..60 * 90u64 {
                now = begun + Duration::from_micros(frame * 16_667);
                link.run(now);
                link.rate = if frame < 60 * 30 { narrow } else { 0 };
                if frame % 60 == 0 {
                    estimates.rotate_left(1);
                    estimates[2] = link.estimate.unwrap_or(narrow);
                    let cap = *estimates.iter().min().unwrap();
                    let (floor, ceiling) = estimator_bitrates(0, Bounds { cap, limit: 10_000_000, alone: true }.ceiling(false), None);
                    link.sides[0].rtc.bwe().set_bitrate(floor, ceiling);
                }
                let bytes = (target(estimates[2], 10_000_000).min(bps) / 8 / 60) as usize;
                let mut api = link.sides[0].rtc.direct_api();
                let stream = api.stream_tx(&VIDEO.into()).unwrap();
                for left in (0..bytes).step_by(PACKET).map(|at| bytes - at) {
                    let write = RtpWrite::new(96.into(), seq.into(), (frame * 1_500) as u32, now, vec![7; left.min(PACKET)]);
                    stream.write_rtp(write.marker(left <= PACKET).nackable(true));
                    seq += 1;
                }
                link.sides[0].rtc.handle_input(Input::Timeout(now)).unwrap();
                link.poll(0, now);
            }
            link.estimate.unwrap()
        }

        /// A steady picture of some two thirds of the estimate leaves no pause that is probed in, and
        /// half as much again as is sent is all the estimate grows to by itself. These four stayed
        /// where they were when the estimator was to look for no more than the cap; the rates beside
        /// them did not.
        #[test]
        fn a_steady_share_alone_finds_a_link_that_is_free_again_while_its_cap_follows_its_estimate() {
            for (narrow, bps) in [(600_000, 320_000), (600_000, 330_000), (1_000_000, 520_000), (1_000_000, 640_000)] {
                let estimate = a_minute_after_the_link_is_free(narrow, bps);
                assert!(estimate > 5_000_000, "a picture of {bps} after a link of {narrow}: the estimate is {estimate}");
            }
        }
    }

    /// The engine as a call opens it, against a stand-in for the node whose path a test can cut, and
    /// which it can have take new ICE credentials and ask for key frames.
    pub(crate) mod in_call {
        use std::{collections::HashSet, sync::Mutex};

        use super::*;
        use crate::{FrameSink, ICE_RESTART_LIMIT, restart};

        const KEY: [u8; KEY_LEN] = [7; KEY_LEN];
        const NEXT_KEY: [u8; KEY_LEN] = [8; KEY_LEN];
        /// The longest a test waits for something that should come at once.
        const SOON: Duration = Duration::from_secs(5);

        /// Opens one sealed frame with the key of its epoch, 0 `KEY` and 1 `NEXT_KEY`. Each with a
        /// decryptor of its own, so that a counter used twice is not refused here.
        pub(crate) fn open(codec: Codec, binding: &pylon_e2ee::Source, sealed: &[u8]) -> (Vec<u8>, pylon_e2ee::FrameInfo) {
            let mut decryptor = pylon_e2ee::Decryptor::new(1);
            for (epoch, key) in [(0, KEY), (1, NEXT_KEY)] {
                decryptor.set_key(pylon_e2ee::Format::from_id(1).unwrap(), epoch, &key);
            }
            let (plain, info) = decryptor.decrypt_with_info(codec, binding, sealed).expect("a frame that opens");
            (plain, info.expect("a trailer"))
        }

        /// An H264 access unit that says which it is: a slice of `bytes`, after SPS and PPS for a
        /// key frame. The slice header parses (first_mb_in_slice, slice_type and the PPS id 0
        /// each), as frame encryption needs.
        fn picture(key: bool, number: u32, bytes: usize) -> Vec<u8> {
            let mut data = Vec::new();
            if key {
                data.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x34, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
            }
            data.extend_from_slice(&[0, 0, 0, 1, if key { 0x65 } else { 0x41 }, 0xe0]);
            // Seven bits a byte under a set one: no start code can appear.
            data.extend((0..4).map(|n| 0x80 | (number >> (7 * n)) as u8 & 0x7f));
            data.resize(data.len() + bytes, 0x55);
            data
        }

        /// Whether `picture` made it a key frame, and its number.
        fn which(picture: &[u8]) -> (bool, u32) {
            let slice = picture.windows(5).rposition(|w| w[..4] == [0, 0, 0, 1]).expect("a slice") + 4;
            let number = picture[slice + 2..slice + 6].iter().enumerate().map(|(n, b)| u32::from(b & 0x7f) << (7 * n)).sum();
            (picture[slice] == 0x65, number)
        }

        /// An engine in a call toward a running stand-in.
        pub(crate) struct Call {
            pub(crate) engine: Engine,
            opened: Opened,
            events: Receiver<Event>,
            seen: Arc<Mutex<Seen>>,
            acts: Sender<Act>,
            /// The path between the two is cut: nothing gets through either way.
            cut: Arc<AtomicBool>,
            stop: Arc<AtomicBool>,
            node: JoinHandle<()>,
        }

        impl Call {
            pub(crate) fn open(mut params: OpenParams, layers: Layers) -> Call {
                let (mut rtc, socket, transport) = loopback_node(&params.router_rtp_capabilities);
                params.transport = transport;
                // A test whose made-up video cannot be sealed opens past the refusal of a call in the
                // clear; every other goes the way a caller does.
                let (engine, opened, events) = if params.e2ee.is_some() {
                    open_in_call(params, layers).unwrap()
                } else {
                    Engine::open_with(params, Some(layers)).unwrap()
                };
                let fingerprint = opened.dtls_parameters["fingerprints"][0]["value"].as_str().unwrap();
                let bytes = fingerprint.split(':').map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
                {
                    let mut api = rtc.direct_api();
                    api.set_remote_fingerprint(Fingerprint { hash_func: "sha-256".into(), bytes });
                    api.start_dtls(false).unwrap();
                }
                let (seen, cut, stop) = (Arc::new(Mutex::new(Seen::default())), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
                let (acts, act_rx) = mpsc::channel();
                let node = {
                    let (seen, cut, stop) = (seen.clone(), cut.clone(), stop.clone());
                    std::thread::spawn(move || run_node(rtc, socket, act_rx, &seen, &cut, &stop))
                };
                Call { engine, opened, events, seen, acts, cut, stop, node }
            }

            /// Does `act` on the stand-in's thread.
            pub(crate) fn on_node<T: Send + 'static>(&self, act: impl FnOnce(&mut Rtc) -> T + Send + 'static) -> T {
                let (answer, answered) = mpsc::channel();
                self.acts.send(Box::new(move |rtc| drop(answer.send(act(rtc))))).unwrap();
                answered.recv_timeout(SOON).unwrap()
            }

            /// Has the stand-in take new ICE credentials, as the node does for `RestartIce`: its
            /// `ice_parameters`.
            fn new_ice(&self) -> Value {
                self.on_node(|rtc| {
                    let creds = IceCreds::new();
                    rtc.direct_api().set_local_ice_credentials(creds.clone());
                    json!({ "usernameFragment": creds.ufrag, "password": creds.pass, "iceLite": true })
                })
            }

            pub(crate) fn ssrc(&self, layer: usize) -> u32 {
                self.opened.rtp_parameters["encodings"][layer]["ssrc"].as_u64().unwrap() as u32
            }

            fn rtx_ssrc(&self, layer: usize) -> u32 {
                self.opened.rtp_parameters["encodings"][layer]["rtx"]["ssrc"].as_u64().unwrap() as u32
            }

            fn seen(&self) -> Seen {
                self.seen.lock().unwrap().clone()
            }

            /// Waits until the stand-in has seen what `wanted` says.
            pub(crate) fn until(&self, what: &str, wanted: impl Fn(&Seen) -> bool) {
                soon(what, || wanted(&self.seen.lock().unwrap()));
            }

            /// The next event `wanted` takes, within `SOON`.
            fn event(&self, wanted: impl Fn(&Event) -> bool) -> Event {
                let deadline = Instant::now() + SOON;
                loop {
                    match self.events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(event) if wanted(&event) => break event,
                        Ok(event @ (Event::Closed(_) | Event::Error { .. })) => panic!("{event:?}"),
                        Ok(_) => {}
                        Err(error) => panic!("no such event: {error}"),
                    }
                }
            }

            pub(crate) fn stats(&self, wanted: impl Fn(&Stats) -> bool) -> Stats {
                match self.event(|e| matches!(e, Event::Stats(stats) if wanted(stats))) {
                    Event::Stats(stats) => stats,
                    _ => unreachable!(),
                }
            }

            /// Stops the stand-in and closes the engine: what was seen and the events left, of which
            /// none is an error and the last is the close asked for.
            pub(crate) fn close(mut self) -> (Seen, Vec<Event>) {
                self.stop.store(true, Ordering::Relaxed);
                self.node.join().unwrap();
                self.engine.close();
                let events: Vec<Event> = self.events.try_iter().collect();
                assert_eq!(events.last(), Some(&Event::Closed(CloseReason::Requested)));
                assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
                let seen = self.seen.lock().unwrap().clone();
                (seen, events)
            }
        }

        /// Waits until `done`, at most `SOON`.
        fn soon(what: &str, done: impl Fn() -> bool) {
            let deadline = Instant::now() + SOON;
            while !done() {
                assert!(Instant::now() < deadline, "not within {SOON:?}: {what}");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// A share in a call: sealed as the stream keyed "s", a router with both H264 profiles and
        /// Opus, and a rate at which nothing waits long in the pacer.
        fn share() -> OpenParams {
            OpenParams {
                router_rtp_capabilities: wire::tests::with_opus(router_with_high()),
                e2ee: Some(E2eeParams { key: KEY, ..stream_e2ee() }),
                video: VideoParams { start_bitrate: 20_000_000, max_bitrate: 20_000_000, codec: VideoCodec::H264 },
                ..params()
            }
        }

        /// A camera in a call: as `share`, sealed as a webcam, its counter starting at 500.
        pub(crate) fn camera() -> OpenParams {
            let binding = SourceBinding { tag: 2, stream_key: None };
            OpenParams { e2ee: Some(E2eeParams { key: KEY, kid: 9, counter: 500, source: binding, ..stream_e2ee() }), ..share() }
        }

        /// What a test has a `Fed` source do.
        enum Order {
            /// A picture of a layer: whether it is a key frame, and its number.
            Send(u8, bool, u32),
            Fail(&'static str),
            End,
            Panic,
            /// Comes back only once the other end is dropped, whatever it is told.
            Hang(Receiver<()>),
        }

        /// A source that does what it is told and nothing else.
        struct Fed {
            orders: Receiver<Order>,
            /// The codec change it took last.
            codec: Arc<Mutex<Option<(VideoCodec, u64)>>>,
            /// The layers' bitrates as last read.
            rates: Arc<Mutex<[Option<u64>; 2]>>,
            /// Set when it is dropped.
            gone: Arc<AtomicBool>,
        }

        /// The test's end of a `Fed` source.
        struct Feeder {
            orders: Sender<Order>,
            codec: Arc<Mutex<Option<(VideoCodec, u64)>>>,
            rates: Arc<Mutex<[Option<u64>; 2]>>,
            gone: Arc<AtomicBool>,
        }

        impl Feeder {
            fn new() -> (Feeder, Box<Fed>) {
                let (orders, order_rx) = mpsc::channel();
                let (codec, rates, gone) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new([None; 2])), Arc::new(AtomicBool::new(false)));
                (Feeder { orders, codec: codec.clone(), rates: rates.clone(), gone: gone.clone() }, Box::new(Fed { orders: order_rx, codec, rates, gone }))
            }

            fn order(&self, order: Order) {
                self.orders.send(order).unwrap();
            }

            /// Pictures of the only layer: a key frame for each `true`, numbered from `first`.
            fn send(&self, first: u32, keys: &[bool]) {
                for (n, key) in keys.iter().enumerate() {
                    self.order(Order::Send(0, *key, first + n as u32));
                }
            }
        }

        impl Drop for Fed {
            fn drop(&mut self) {
                self.gone.store(true, Ordering::Relaxed);
            }
        }

        /// Pushes until the engine takes it. False once it is gone.
        fn push(sink: &crate::FrameSink, frame: &EncodedFrame) -> bool {
            loop {
                match sink.push(frame.clone()) {
                    Ok(()) => return true,
                    Err(crate::PushError::Closed) => return false,
                    Err(crate::PushError::Full) => std::thread::sleep(Duration::from_micros(200)),
                }
            }
        }

        impl Source for Fed {
            fn run(&mut self, sink: crate::FrameSink, control: &SourceControl) {
                let mut stream = 0;
                while !control.stopped() {
                    if let Some(change) = control.take_codec_wanted() {
                        stream = change.1;
                        *self.codec.lock().unwrap() = Some(change);
                    }
                    *self.rates.lock().unwrap() = control.layer_bitrates();
                    match self.orders.recv_timeout(Duration::from_millis(1)) {
                        Ok(Order::Send(layer, key, number)) => {
                            let frame = EncodedFrame { data: picture(key, number, 200), key, capture_time: Instant::now(), stream, layer };
                            if !push(&sink, &frame) {
                                return;
                            }
                        }
                        Ok(Order::Fail(why)) => return control.fail(why),
                        Ok(Order::End) => return,
                        Ok(Order::Panic) => panic!("a source that panics"),
                        Ok(Order::Hang(released)) => drop(released.recv()),
                        Err(_) => {}
                    }
                }
            }
        }

        /// A frame a `Pairs` source pushed: its number is its place among them.
        #[derive(Clone)]
        struct Pushed {
            pair: u32,
            layer: u8,
            key: bool,
            data: Vec<u8>,
        }

        /// What a `Pairs` source shows its test.
        #[derive(Default)]
        struct Shown {
            pushed: Mutex<Vec<Pushed>>,
            /// The bitrates the engine gave the two layers, as last read.
            rates: Mutex<[Option<u64>; 2]>,
            /// The next picture is a key frame.
            key: AtomicBool,
        }

        /// A camera's source as far as the engine sees one: from each picture a frame of every layer
        /// that has a bitrate, the lowest first, a key frame of all when one is wanted or a layer
        /// comes back. It makes as many pictures as it is let.
        struct Pairs {
            let_go: Receiver<u32>,
            shown: Arc<Shown>,
        }

        impl Pairs {
            fn new() -> (Sender<u32>, Arc<Shown>, Box<Pairs>) {
                let (go, let_go) = mpsc::channel();
                let shown = Arc::new(Shown::default());
                (go, shown.clone(), Box::new(Pairs { let_go, shown }))
            }
        }

        impl Source for Pairs {
            fn run(&mut self, sink: crate::FrameSink, control: &SourceControl) {
                let (mut pair, mut left, mut key, mut had) = (0, 0, true, [false; 2]);
                while !control.stopped() {
                    let rates = control.layer_bitrates();
                    *self.shown.rates.lock().unwrap() = rates;
                    key |= control.take_key_frame_wanted();
                    self.shown.key.store(key, Ordering::Relaxed);
                    if left == 0 {
                        left = self.let_go.recv_timeout(Duration::from_millis(1)).unwrap_or(0);
                        continue;
                    }
                    left -= 1;
                    key |= (0..2).any(|n| rates[n].is_some() && !had[n]);
                    had = rates.map(|rate| rate.is_some());
                    let capture_time = Instant::now();
                    for layer in (0..2u8).filter(|layer| had[usize::from(*layer)]) {
                        let data = {
                            let mut pushed = self.shown.pushed.lock().unwrap();
                            // The large layer's frames take several packets.
                            let data = picture(key, pushed.len() as u32, if layer == 0 { 300 } else { 2_500 });
                            pushed.push(Pushed { pair, layer, key, data: data.clone() });
                            data
                        };
                        if !push(&sink, &EncodedFrame { data, key, capture_time, stream: 0, layer }) {
                            return;
                        }
                    }
                    key = false;
                    pair += 1;
                }
            }
        }

        const BOTH: LayerCaps = LayerCaps { small_bps: 300_000, large_bps: Some(2_500_000), seek_bps: 0 };

        #[test]
        fn both_layers_seal_through_one_counter_and_no_nonce_comes_twice() {
            let mut call = Call::open(camera(), Layers::Two);
            let (small, large) = (call.ssrc(0), call.ssrc(1));
            let (go, shown, source) = Pairs::new();
            call.engine.start(source).unwrap();
            let came = |s: usize, l: usize| call.until(&format!("{s} small and {l} large frames"), |seen| seen.ends(small) >= s && seen.ends(large) >= l);
            go.send(100).unwrap();
            came(100, 100);
            // A key change in between.
            call.engine.set_key(1, 1, NEXT_KEY).unwrap();
            go.send(50).unwrap();
            came(150, 150);
            // The large layer shed for 50 pictures, and back.
            call.engine.set_layers(LayerCaps { large_bps: None, ..BOTH }).unwrap();
            soon("the large layer shed", || shown.rates.lock().unwrap()[1].is_none());
            go.send(50).unwrap();
            came(200, 150);
            call.engine.set_layers(BOTH).unwrap();
            soon("the large layer back", || shown.rates.lock().unwrap()[1].is_some());
            go.send(100).unwrap();
            came(300, 250);
            let (seen, _) = call.close();

            // Every frame of both, as the far end puts it together: (number, epoch, counter).
            let webcam = pylon_e2ee::Source::webcam();
            assert_eq!(webcam.tag(), 2);
            let pushed = shown.pushed.lock().unwrap();
            let mut sealed = Vec::new();
            for (layer, ssrc, rid, frames) in [(0, small, "r0", 300), (1, large, "r1", 250)] {
                assert!(seen.unbroken(ssrc));
                assert!(seen.of(ssrc).iter().all(|p| p.pt == 100 && p.mid.as_deref() == Some("0") && p.rid.as_deref() == Some(rid)));
                let whole = seen.frames(ssrc);
                assert_eq!(whole.len(), frames);
                for frame in whole {
                    let (plain, info) = open(Codec::H264, &webcam, &frame.data);
                    let (_, number) = which(&plain);
                    let made = &pushed[number as usize];
                    assert_eq!((made.layer, &made.data), (layer, &plain));
                    assert_eq!(info.kid, 9);
                    sealed.push((number, info.epoch, info.counter));
                }
            }
            assert_eq!(sealed.len(), pushed.len());

            // No nonce twice: the kid is one, so each epoch and counter once.
            let nonces: HashSet<(u8, u32)> = sealed.iter().map(|(_, epoch, counter)| (*epoch, *counter)).collect();
            assert_eq!(nonces.len(), sealed.len(), "a counter was used twice under one key");
            // One counter across both layers: up by one from each frame sent to the next, whichever
            // layer it is of, through the key change and the shed.
            sealed.sort_unstable();
            assert_eq!(sealed.iter().map(|s| s.2).collect::<Vec<_>>(), (500..500 + sealed.len() as u32).collect::<Vec<_>>());
            assert!(sealed.windows(2).all(|w| w[1].1 >= w[0].1));
            assert_eq!((sealed[0].1, sealed.last().unwrap().1), (0, 1));
            // The large layer's frames stopped with the 150th picture and began again with a key
            // frame of both from the 201st.
            let of_large: Vec<u32> = pushed.iter().filter(|p| p.layer == 1).map(|p| p.pair).collect();
            assert_eq!(of_large, (0..150).chain(200..300).collect::<Vec<_>>());
            assert!(pushed.iter().filter(|p| p.pair == 200).all(|p| p.key));
        }

        #[test]
        fn a_cut_path_carries_the_same_stream_again_after_an_ice_restart_its_counter_going_on() {
            restart::TEST_TIMING.set(Some(restart::QUICK_STUN));
            let mut call = Call::open(share(), Layers::One);
            let ssrc = call.ssrc(0);
            call.engine.start(Box::new(looping_h264())).unwrap();
            call.until("frames before the cut", |seen| seen.ends(ssrc) >= 10);

            call.cut.store(true, Ordering::Relaxed);
            call.event(|e| *e == Event::IceState(IceState::Disconnected));
            let before = call.seen().of(ssrc).last().unwrap().seq;
            let ice = call.new_ice();
            call.cut.store(false, Ordering::Relaxed);
            call.engine.restart_ice(&ice, ICE_RESTART_LIMIT).unwrap();
            let outcome = call.event(|e| matches!(e, Event::Call(CallNews::IceRestart(_))));
            assert_eq!(outcome, Event::Call(CallNews::IceRestart(IceRestartOutcome::Connected)));
            let restarted = call.seen().of(ssrc).last().unwrap().seq;
            call.until("frames after the restart", |seen| seen.got.iter().filter(|p| p.ssrc == ssrc && p.marker && p.seq > restarted).count() >= 20);
            let (seen, events) = call.close();

            // The numbering went straight on through what the cut lost, and the frame counter with
            // it. (What the cut lost and is still kept is resent afterwards, so in the end little or
            // nothing is missing; the first packet to come after the cut shows what was.)
            assert!(seen.got.iter().all(|p| p.ssrc == ssrc));
            let lost = seen.got.iter().find(|p| p.seq > before).unwrap().seq - before;
            assert!(lost > 10, "{lost} packets lost to the cut");
            let stream = pylon_e2ee::Source::stream("s").unwrap();
            let frames = seen.frames(ssrc);
            let counters: Vec<u32> = frames.iter().map(|frame| open(Codec::H264, &stream, &frame.data).1.counter).collect();
            assert!(counters.windows(2).all(|c| c[1] > c[0]), "{counters:?}");
            assert!(frames.last().unwrap().seq > restarted && frames[0].seq < before);
            // DTLS never began again.
            assert!(!events.contains(&Event::Connected), "{events:?}");
        }

        #[test]
        fn an_ice_restart_the_node_does_not_answer_fails_at_its_limit_and_a_newer_one_supersedes_it() {
            let mut call = Call::open(share(), Layers::One);
            let ssrc = call.ssrc(0);
            call.engine.start(Box::new(looping_h264())).unwrap();
            call.until("frames", |seen| seen.ends(ssrc) >= 5);
            let restarted = || match call.event(|e| matches!(e, Event::Call(CallNews::IceRestart(_)))) {
                Event::Call(CallNews::IceRestart(outcome)) => outcome,
                _ => unreachable!(),
            };
            let wrong = json!({ "usernameFragment": "notthenodes", "password": "notthenodespasswordnotthenodes", "iceLite": true });
            assert!(matches!(call.engine.restart_ice(&json!({}), ICE_RESTART_LIMIT), Err(Error::InvalidParameters(_))));
            call.engine.restart_ice(&wrong, Duration::from_millis(300)).unwrap();
            assert_eq!(restarted(), IceRestartOutcome::Failed { reason: "not connected within 300 ms".into() });
            call.engine.restart_ice(&wrong, ICE_RESTART_LIMIT).unwrap();
            call.engine.restart_ice(&call.new_ice(), ICE_RESTART_LIMIT).unwrap();
            assert_eq!(restarted(), IceRestartOutcome::Superseded);
            assert_eq!(restarted(), IceRestartOutcome::Connected);
            let now = call.seen().ends(ssrc);
            call.until("frames after the restarts", |seen| seen.ends(ssrc) >= now + 10);
            call.close();
        }

        /// The numbers of the frames of `ssrc` in the order sent, all of them opened as the share's
        /// pictures, on sequence numbers without a gap and rising timestamps, and their counters.
        fn share_numbers(seen: &Seen, ssrc: u32) -> (Vec<u32>, Vec<u32>) {
            assert!(seen.unbroken(ssrc));
            let frames = seen.frames(ssrc);
            assert!(frames.windows(2).all(|f| (1..1 << 31).contains(&f[1].timestamp.wrapping_sub(f[0].timestamp))));
            let stream = pylon_e2ee::Source::stream("s").unwrap();
            frames.iter().map(|frame| open(Codec::H264, &stream, &frame.data)).map(|(plain, info)| (which(&plain).1, info.counter)).unzip()
        }

        #[test]
        fn another_source_goes_on_with_the_stream_without_a_gap_from_its_first_key_frame() {
            let mut call = Call::open(share(), Layers::One);
            let ssrc = call.ssrc(0);
            let (first, source) = Feeder::new();
            assert_eq!(call.engine.replace_source(Feeder::new().1), Err(Error::InvalidState("not started")));
            call.engine.start(source).unwrap();
            first.send(0, &[true, false, false]);
            call.until("the first source's frames", |seen| seen.ends(ssrc) == 3);

            let (second, source) = Feeder::new();
            call.engine.replace_source(source).unwrap();
            // The old one is stopped and gone, with what it still had to send.
            soon("the first source gone", || first.gone.load(Ordering::Relaxed));
            // Frames that refer to pictures no viewer has are not sent.
            second.send(10, &[false, false, true, false]);
            call.until("the second source's frames", |seen| seen.ends(ssrc) == 5);
            let (seen, events) = call.close();
            assert!(second.gone.load(Ordering::Relaxed));
            assert_eq!(share_numbers(&seen, ssrc), (vec![0, 1, 2, 12, 13], vec![0, 1, 2, 3, 4]));
            assert!(!events.iter().any(|e| matches!(e, Event::Call(_))), "{events:?}");
        }

        #[test]
        fn a_source_that_never_returns_is_left_behind_and_the_one_in_its_place_is_sent() {
            let mut call = Call::open(share(), Layers::One);
            let ssrc = call.ssrc(0);
            let (first, source) = Feeder::new();
            call.engine.start(source).unwrap();
            first.send(0, &[true]);
            let (release, hung) = mpsc::channel();
            first.order(Order::Hang(hung));
            call.until("the first source's frame", |seen| seen.ends(ssrc) == 1);

            let (second, source) = Feeder::new();
            call.engine.replace_source(source).unwrap();
            second.send(1, &[true, false]);
            call.until("the second source's frames", |seen| seen.ends(ssrc) == 3);
            // The transport goes on beside the stuck one: its statistics too.
            call.stats(|stats| stats.frames_sent == 3);
            assert!(!first.gone.load(Ordering::Relaxed));
            // The close waits for every source.
            drop(release);
            let (seen, _) = call.close();
            assert!(first.gone.load(Ordering::Relaxed) && second.gone.load(Ordering::Relaxed));
            assert_eq!(share_numbers(&seen, ssrc).0, vec![0, 1, 2]);
        }

        #[test]
        fn a_source_put_in_during_or_after_a_codec_change_starts_in_the_new_codec() {
            let mut call = Call::open(OpenParams { video: VideoParams { codec: VideoCodec::H264High, ..share().video }, ..share() }, Layers::One);
            let ssrc = call.ssrc(0);
            let (first, source) = Feeder::new();
            call.engine.start(source).unwrap();
            first.send(0, &[true]);
            call.until("the first codec's frame", |seen| seen.ends(ssrc) == 1);

            // The node does not have the new stream yet: nothing of the new source goes.
            let rtp = call.engine.set_codec(VideoCodec::H264).unwrap();
            let next = rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
            let (second, source) = Feeder::new();
            call.engine.replace_source(source).unwrap();
            second.send(10, &[true, false]);
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(*second.codec.lock().unwrap(), None);
            call.engine.start_stream().unwrap();
            soon("the codec change taken", || *second.codec.lock().unwrap() == Some((VideoCodec::H264, 1)));
            second.send(20, &[true, false]);
            call.until("the new codec's frames", |seen| seen.ends(next) == 2);

            // One put in after the change is asked for the stream's codec at once.
            let (third, source) = Feeder::new();
            call.engine.replace_source(source).unwrap();
            soon("the codec of the stream", || *third.codec.lock().unwrap() == Some((VideoCodec::H264, 1)));
            third.send(30, &[true]);
            call.until("the third source's frame", |seen| seen.ends(next) == 3);
            let (seen, _) = call.close();
            assert_eq!(share_numbers(&seen, ssrc).0, vec![0]);
            assert_eq!(share_numbers(&seen, next).0, vec![20, 21, 30]);
            assert!(seen.of(next).iter().all(|p| p.pt == 100));
        }

        #[test]
        fn a_source_that_fails_ends_or_panics_is_told_and_another_sends_in_its_place() {
            for (order, told) in [(Order::Fail("the encoder stopped"), "the encoder stopped"), (Order::End, "the source ended"), (Order::Panic, "the source ended")] {
                let mut call = Call::open(share(), Layers::One);
                let ssrc = call.ssrc(0);
                let (first, source) = Feeder::new();
                call.engine.start(source).unwrap();
                first.send(0, &[true, false]);
                call.until("the first source's frames", |seen| seen.ends(ssrc) == 2);
                first.order(order);
                let news = call.event(|e| matches!(e, Event::Call(_)));
                assert_eq!(news, Event::Call(CallNews::SourceFailed { message: told.into() }));
                let (second, source) = Feeder::new();
                call.engine.replace_source(source).unwrap();
                second.send(2, &[true, false]);
                call.until("the second source's frames", |seen| seen.ends(ssrc) == 4);
                let (seen, events) = call.close();
                assert_eq!(share_numbers(&seen, ssrc), (vec![0, 1, 2, 3], vec![0, 1, 2, 3]));
                // Told once.
                assert!(!events.iter().any(|e| matches!(e, Event::Call(_))), "{events:?}");
            }
        }

        #[test]
        fn paused_nothing_is_sealed_or_sent_and_it_goes_on_from_a_key_frame() {
            let mut call = Call::open(OpenParams { audio: Some(AudioParams::default()), ..share() }, Layers::One);
            let (picture, rtx) = (call.ssrc(0), call.rtx_ssrc(0));
            let sound = call.opened.audio_rtp_parameters.as_ref().unwrap()["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
            // A key frame every fourth of 60 a second, and 50 packets of sound.
            call.engine.start(Box::new(looping_h264())).unwrap();
            call.engine.start_audio(Box::new(Numbered::new(1500))).unwrap();
            let came = |video: usize, audio: usize| call.until("frames and sound", |seen| seen.ends(picture) >= video && seen.of(sound).len() >= audio);
            came(10, 10);
            call.engine.set_paused(true).unwrap();
            // What was sealed before is on its way.
            soon("quiet for 100 ms", || {
                let seen = call.seen.lock().unwrap();
                seen.wire.iter().rfind(|(_, ssrc)| [picture, sound].contains(ssrc)).is_some_and(|(at, _)| at.elapsed() > Duration::from_millis(100))
            });
            let quiet_from = Instant::now();
            std::thread::sleep(Duration::from_millis(400));
            let quiet_to = Instant::now();
            let before = call.seen();
            call.engine.set_paused(false).unwrap();
            came(before.ends(picture) + 10, before.of(sound).len() + 10);
            let (seen, _) = call.close();

            // In the quiet only padding: the resend stream's, or the estimator's probes on SSRC 0.
            let sent: Vec<u32> = seen.wire.iter().filter(|(at, _)| (quiet_from..quiet_to).contains(at)).map(|(_, ssrc)| *ssrc).filter(|s| ![rtx, 0].contains(s)).collect();
            assert_eq!(sent, Vec::<u32>::new());
            // Nothing was sealed either: 400 ms of both would have taken some 44 counters. (Sound
            // lost on the way to the test's socket is not resent.)
            let (stream, stream_audio) = (pylon_e2ee::Source::stream("s").unwrap(), pylon_e2ee::Source::stream_audio("s").unwrap());
            let video: Vec<(bool, u32, u32)> = seen.frames(picture).iter().map(|f| (f, open(Codec::H264, &stream, &f.data))).map(|(f, (plain, info))| (which_type(&plain), f.timestamp, info.counter)).collect();
            let audio: Vec<u32> = seen.of(sound).iter().map(|p| open(Codec::Opus, &stream_audio, &p.payload).1.counter).collect();
            let counters: HashSet<u32> = video.iter().map(|v| v.2).chain(audio.iter().copied()).collect();
            let missing = counters.iter().max().unwrap() + 1 - counters.len() as u32;
            assert!(missing <= 5, "{missing} counters went to nothing that came");
            // The picture goes on without a gap, over the pause in its timestamps, from a key frame.
            assert!(seen.unbroken(picture));
            let resumed: Vec<bool> = video.windows(2).filter(|v| v[1].1.wrapping_sub(v[0].1) > 400 * 90).map(|v| v[1].0).collect();
            assert_eq!(resumed, vec![true]);
            // So does the sound, marked as after any break.
            let of_sound = seen.of(sound);
            let resumed: Vec<bool> = of_sound.windows(2).filter(|p| p[1].timestamp.wrapping_sub(p[0].timestamp) > 400 * 48).map(|p| p[1].marker).collect();
            assert_eq!(resumed, vec![true]);
        }

        /// Whether an access unit's last unit is an IDR slice.
        fn which_type(picture: &[u8]) -> bool {
            h264::nal_units(picture).last().is_some_and(|nal| h264::nal_type(nal) == 5)
        }

        #[test]
        fn paused_the_stream_preview_goes_on_and_a_resume_asks_the_source_for_a_key_frame() {
            let mut call = Call::open(camera(), Layers::Two);
            let (go, shown, source) = Pairs::new();
            let previewed = Arc::new(Mutex::new(Vec::new()));
            let tap: PreviewTap = {
                let previewed = previewed.clone();
                Box::new(move |frame: PreviewFrame| {
                    previewed.lock().unwrap().push(which(&frame.data));
                    true
                })
            };
            let previews = |count: usize| soon(&format!("{count} previews"), || previewed.lock().unwrap().len() >= count);
            call.engine.set_stream_preview(Some(tap)).unwrap();
            call.engine.set_paused(true).unwrap();
            call.engine.start(source).unwrap();
            go.send(3).unwrap();
            // The first small frame, before a large one was seen, then the large layer's.
            previews(4);
            assert!(!shown.pushed.lock().unwrap().iter().skip(2).any(|p| p.key));
            call.engine.set_paused(false).unwrap();
            soon("the source asked", || shown.key.load(Ordering::Relaxed));
            go.send(2).unwrap();
            let ssrcs = [call.ssrc(0), call.ssrc(1)];
            call.until("the frames after the pause", |seen| ssrcs.iter().all(|ssrc| seen.ends(*ssrc) == 2));
            previews(6);
            let (seen, _) = call.close();
            let pushed = shown.pushed.lock().unwrap();
            for ssrc in ssrcs {
                let numbers = seen.frames(ssrc).into_iter().map(|frame| which(&open(Codec::H264, &pylon_e2ee::Source::webcam(), &frame.data).0));
                let sent: Vec<(bool, u32)> = numbers.map(|(key, number)| (key, pushed[number as usize].pair)).collect();
                assert_eq!(sent, vec![(true, 3), (false, 4)]);
            }
            // In the preview every picture once, large but for the first.
            let previewed = previewed.lock().unwrap();
            let large = |number: u32| pushed[number as usize].layer == 1;
            assert_eq!(previewed[0], (true, 0));
            assert_eq!(previewed[1], (true, 1));
            assert!(previewed[1..].iter().all(|(_, number)| large(*number)));
            assert!(previewed.windows(2).all(|p| p[1].1 > p[0].1));
        }

        #[test]
        fn stream_preview_falls_back_to_layer_0_when_layer_1_stops_and_returns_when_it_resumes() {
            let mut call = Call::open(camera(), Layers::Two);
            let (feeder, source) = Feeder::new();
            let previewed = Arc::new(Mutex::new(Vec::new()));
            let tap: PreviewTap = {
                let previewed = previewed.clone();
                Box::new(move |frame: PreviewFrame| {
                    previewed.lock().unwrap().push(which(&frame.data));
                    true
                })
            };
            call.engine.set_stream_preview(Some(tap)).unwrap();
            call.engine.start(source).unwrap();
            let send = |frames: &[(u8, bool, u32)]| frames.iter().for_each(|(layer, key, number)| feeder.order(Order::Send(*layer, *key, *number)));
            let previews = |count: usize| soon(&format!("{count} previews"), || previewed.lock().unwrap().len() >= count);

            // Start with both layers so preview latches onto layer 1.
            send(&[(0, true, 0), (1, true, 1)]);
            previews(2);

            // Layer 1 stops arriving while layer 0 continues.
            send(&[(0, false, 2), (0, false, 3), (0, false, 4), (0, true, 5), (0, false, 6)]);
            previews(4);
            let after_fallback = previewed.lock().unwrap().clone();
            assert_eq!(&after_fallback[2..4], &[(true, 5), (false, 6)]);

            // Layer 1 resumes and takes the preview back.
            send(&[(1, true, 7), (1, false, 8)]);
            previews(6);
            let after_resume = previewed.lock().unwrap().clone();
            assert_eq!(&after_resume[4..6], &[(true, 7), (false, 8)]);
            call.close();
        }

        #[test]
        fn sound_added_after_the_open_is_sealed_as_the_streams_audio_and_may_end_and_be_added_again() {
            let mut call = Call::open(share(), Layers::One);
            assert_eq!((&call.opened.audio_rtp_parameters, &call.opened.audio_error), (&None, &None));
            call.on_node(|rtc| {
                for mid in ["a1", "a2"] {
                    rtc.direct_api().declare_media(mid.into(), MediaKind::Audio);
                }
            });
            assert_eq!(call.engine.start_audio(Counting::endless()), Err(Error::InvalidState("opened without audio")));
            assert!(call.engine.end_audio().is_ok(), "nothing to end is no error");
            call.engine.start(Box::new(looping_h264())).unwrap();
            let picture = call.ssrc(0);
            call.until("a picture", |seen| seen.ends(picture) >= 1);

            let binding = pylon_e2ee::Source::stream_audio("s").unwrap();
            assert_eq!(binding.tag(), 4);
            let cname = call.opened.rtp_parameters["rtcp"]["cname"].clone();
            let mut sounds: Vec<u32> = Vec::new();
            // Ended on purpose the first time, by its source the second, on when closed the third.
            for (n, mid) in ["a0", "a1", "a2"].into_iter().enumerate() {
                assert!(matches!(call.engine.add_audio(AudioParams { bitrate: 1, ptime_ms: 20 }), Err(Error::InvalidParameters(_))));
                let rtp = call.engine.add_audio(AudioParams::default()).unwrap();
                assert_eq!((&rtp["mid"], &rtp["rtcp"]["cname"], &rtp["codecs"][0]["payloadType"]), (&json!(mid), &cname, &json!(111)));
                assert_eq!(call.engine.add_audio(AudioParams::default()), Err(Error::InvalidState("the audio is on")));
                let ssrc = rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
                assert!(ssrc != picture && ssrc != call.rtx_ssrc(0) && !sounds.contains(&ssrc));
                sounds.push(ssrc);
                call.engine.start_audio(Box::new(Numbered::new(1500))).unwrap();
                call.until("sound", |seen| seen.of(ssrc).len() >= 5);
                if n == 0 {
                    assert!(call.stats(|_| true).audio.is_some());
                    call.engine.end_audio().unwrap();
                    call.stats(|stats| stats.audio.is_none());
                } else if n == 1 {
                    call.engine.fail_audio("test: audio ended").unwrap();
                    call.event(|e| matches!(e, Event::AudioFailed { .. }));
                }
            }
            let (seen, events) = call.close();
            assert!(!events.iter().any(|e| matches!(e, Event::AudioFailed { .. })), "{events:?}");
            // Every packet opens as stream audio, on counters that rise from one sound to the next
            // and that no picture has.
            let mut counters: Vec<u32> = Vec::new();
            for (ssrc, mid) in sounds.iter().zip(["a0", "a1", "a2"]) {
                assert!(seen.of(*ssrc).iter().any(|p| p.mid.as_deref() == Some(mid)));
                counters.extend(seen.of(*ssrc).iter().map(|p| open(Codec::Opus, &binding, &p.payload).1.counter));
            }
            assert!(counters.windows(2).all(|c| c[1] > c[0]), "{counters:?}");
            let stream = pylon_e2ee::Source::stream("s").unwrap();
            assert!(seen.unbroken(picture));
            assert!(seen.frames(picture).iter().all(|f| !counters.contains(&open(Codec::H264, &stream, &f.data).1.counter)));

            // A camera has no stream key to bind sound with.
            let (engine, _, _) = open_in_call(camera(), Layers::Two).unwrap();
            assert!(matches!(engine.add_audio(AudioParams::default()), Err(Error::InvalidParameters(why)) if why.contains("source tag 2")));
            // A router without Opus has none to add.
            let (engine, _, _) = open_in_call(OpenParams { router_rtp_capabilities: router_with_high(), ..share() }, Layers::One).unwrap();
            assert!(engine.add_audio(AudioParams::default()).is_err());
        }

        /// Hands out its control and then only waits.
        struct Shows(Sender<Arc<SourceControl>>);

        impl Source for Shows {
            fn run(&mut self, _sink: FrameSink, control: &SourceControl) {
                let shown = Arc::new(SourceControl::default());
                self.0.send(shown.clone()).unwrap();
                while !control.stopped() {
                    shown.set_max_bitrate(control.max_bitrate(), control.bitrate_cap());
                    shown.set_target_bitrate(control.target_bitrate());
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        #[test]
        fn a_shares_source_is_held_to_its_cap_and_told_the_limit_that_does_not_move_with_it() {
            let mut call = Call::open(share(), Layers::One);
            let (shows, shown) = mpsc::channel();
            call.engine.start(Box::new(Shows(shows.clone()))).unwrap();
            let control = shown.recv_timeout(SOON).unwrap();
            let told = |control: &SourceControl| (control.max_bitrate(), control.bitrate_cap());
            soon("what it opened with", || told(&control) == (20_000_000, 20_000_000));
            call.engine.set_share_cap(1_700_000, 10_000_000, false).unwrap();
            soon("the cap", || told(&control) == (10_000_000, 1_700_000) && control.target_bitrate() == 1_700_000);
            // Another source goes on from it.
            call.engine.replace_source(Box::new(Shows(shows))).unwrap();
            let control = shown.recv_timeout(SOON).unwrap();
            soon("the same for the next source", || told(&control) == (10_000_000, 1_700_000) && control.target_bitrate() == 1_700_000);
            // One maximum is both.
            call.engine.set_max_bitrate(4_000_000).unwrap();
            soon("one maximum", || told(&control) == (4_000_000, 4_000_000));
            for (cap, limit) in [(0, 1), (1, 0), (u64::MAX, 1), (1, u64::MAX)] {
                assert!(matches!(call.engine.set_share_cap(cap, limit, true), Err(Error::InvalidParameters(_))), "{cap} of {limit}");
            }
            call.close();

            let (engine, _, _) = Engine::open(params()).unwrap();
            assert!(matches!(engine.set_share_cap(1, 1, true), Err(Error::InvalidState(_))));
            let (engine, _, _) = open_in_call(camera(), Layers::Two).unwrap();
            assert!(matches!(engine.set_share_cap(1, 1, true), Err(Error::InvalidState(_))));
        }

        #[test]
        fn two_layers_are_offered_as_the_node_takes_them_and_the_large_one_alone_when_it_does_not() {
            let (mut engine, opened, _) = open_in_call(camera(), Layers::Two).unwrap();
            let rtp = &opened.rtp_parameters;
            let id = |encoding: usize, rtx: bool| {
                let encoding = &rtp["encodings"][encoding];
                (if rtx { &encoding["rtx"]["ssrc"] } else { &encoding["ssrc"] }).as_u64().unwrap()
            };
            let ssrcs: HashSet<u64> = [id(0, false), id(0, true), id(1, false), id(1, true)].into();
            assert!(ssrcs.len() == 4 && !ssrcs.contains(&0));
            let large = json!({ "rid": "r1", "ssrc": id(1, false), "rtx": { "ssrc": id(1, true) }, "maxBitrate": 2_500_000 });
            assert_eq!(rtp["encodings"], json!([{ "rid": "r0", "ssrc": id(0, false), "rtx": { "ssrc": id(0, true) }, "maxBitrate": 300_000 }, large]));
            assert_eq!(rtp["mid"], "0");
            assert_eq!(rtp["codecs"].as_array().unwrap().len(), 2);
            assert_eq!((&rtp["codecs"][0]["payloadType"], &rtp["codecs"][0]["parameters"]["profile-level-id"]), (&json!(100), &json!("420034")));
            let ids = |rtp: &Value| rtp["headerExtensions"].as_array().unwrap().iter().map(|e| e["id"].as_u64().unwrap()).collect::<Vec<_>>();
            assert_eq!(ids(rtp), vec![1, 4, 5, 2, 3]);

            // The large layer alone: as before but for the encodings. Asked again, the same.
            let mut alone = rtp.clone();
            alone["encodings"] = json!([large]);
            assert_eq!(engine.single_layer(), Ok(alone.clone()));
            assert_eq!(engine.single_layer(), Ok(alone));
            engine.close();

            // A router that lists no rid extensions: left out, the SSRCs say which layer it is.
            let mut bare = camera();
            bare.router_rtp_capabilities["headerExtensions"].as_array_mut().unwrap().retain(|e| ![2, 3].contains(&e["preferredId"].as_u64().unwrap()));
            let (_engine, opened, _) = open_in_call(bare, Layers::Two).unwrap();
            assert_eq!(ids(&opened.rtp_parameters), vec![1, 4, 5]);
            assert_eq!(opened.rtp_parameters["encodings"][1]["rid"], "r1");

            // One layer is offered as outside a call.
            let (engine, opened, _) = open_in_call(share(), Layers::One).unwrap();
            assert_eq!(ids(&opened.rtp_parameters), vec![1, 4, 5]);
            let encodings = opened.rtp_parameters["encodings"].as_array().unwrap();
            assert_eq!(encodings.len(), 1);
            assert_eq!(encodings[0].as_object().unwrap().keys().collect::<Vec<_>>(), vec!["rtx", "ssrc"]);
            assert!(matches!(engine.set_layers(BOTH), Err(Error::InvalidState(_))));
            assert!(matches!(engine.single_layer(), Err(Error::InvalidState(_))));
            // Two are the router's Baseline H264 alone, with one place that sets their bitrates.
            for codec in [VideoCodec::H264High, VideoCodec::Av1] {
                let other = OpenParams { video: VideoParams { codec, ..camera().video }, ..camera() };
                assert!(matches!(open_in_call(other, Layers::Two), Err(Error::InvalidParameters(_))));
            }
            let (engine, _, _) = open_in_call(camera(), Layers::Two).unwrap();
            assert!(matches!(engine.set_codec(VideoCodec::H264), Err(Error::InvalidState(_))));
            assert!(matches!(engine.set_max_bitrate(1_000_000), Err(Error::InvalidState(_))));
            for caps in [LayerCaps { small_bps: 0, ..BOTH }, LayerCaps { large_bps: Some(0), ..BOTH }, LayerCaps { seek_bps: u64::MAX, ..BOTH }, LayerCaps { large_bps: Some(u64::MAX), ..BOTH }] {
                assert!(matches!(engine.set_layers(caps), Err(Error::InvalidParameters(_))), "{caps:?}");
            }
        }

        #[test]
        fn the_large_layer_alone_is_sent_on_its_own_ssrc_and_the_source_is_asked_for_no_other() {
            let mut call = Call::open(camera(), Layers::Two);
            let (small, large) = (call.ssrc(0), call.ssrc(1));
            call.engine.single_layer().unwrap();
            let (feeder, source) = Feeder::new();
            call.engine.start(source).unwrap();
            // A small frame all the same goes nowhere, and takes no counter.
            for (n, layer) in [0, 1, 0, 1].into_iter().enumerate() {
                feeder.order(Order::Send(layer, n < 2, n as u32));
            }
            call.until("the large frames", |seen| seen.ends(large) == 2);
            let (go, shown, source) = Pairs::new();
            call.engine.replace_source(source).unwrap();
            go.send(1).unwrap();
            call.until("the source's large frame", |seen| seen.ends(large) == 3);
            assert!(matches!(*shown.rates.lock().unwrap(), [None, Some(_)]));
            let (seen, _) = call.close();
            assert!(!seen.wire.iter().any(|(_, ssrc)| *ssrc == small));
            let counters: Vec<u32> = seen.frames(large).iter().map(|f| open(Codec::H264, &pylon_e2ee::Source::webcam(), &f.data).1.counter).collect();
            assert_eq!(counters, vec![500, 501, 502]);
        }

        #[test]
        fn a_shed_layer_is_not_sent_whatever_the_source_makes_and_comes_back_from_a_key_frame() {
            let mut call = Call::open(camera(), Layers::Two);
            let (small, large) = (call.ssrc(0), call.ssrc(1));
            let (feeder, source) = Feeder::new();
            call.engine.start(source).unwrap();
            let sent = |s: usize, l: usize| call.until(&format!("{s} small and {l} large frames"), |seen| seen.ends(small) == s && seen.ends(large) == l);
            let send = |frames: &[(u8, bool, u32)]| frames.iter().for_each(|(layer, key, number)| feeder.order(Order::Send(*layer, *key, *number)));
            send(&[(0, true, 0), (1, true, 1)]);
            sent(1, 1);
            call.engine.set_layers(LayerCaps { large_bps: None, ..BOTH }).unwrap();
            soon("the large layer shed", || feeder.rates.lock().unwrap()[1].is_none());
            let shed = Instant::now();
            send(&[(0, false, 2), (1, false, 3), (0, false, 4), (1, true, 5)]);
            sent(3, 1);
            call.engine.set_layers(BOTH).unwrap();
            soon("the large layer back", || feeder.rates.lock().unwrap()[1].is_some());
            let back = Instant::now();
            // The viewers' decoder has none of what was shed: nothing until a key frame.
            send(&[(0, false, 6), (1, false, 7), (0, true, 8), (1, true, 9), (0, false, 10), (1, false, 11)]);
            sent(6, 3);
            let (seen, _) = call.close();
            assert!(!seen.wire.iter().any(|(at, ssrc)| *ssrc == large && (shed..back).contains(at)));
            let sealed = |ssrc| -> Vec<(u32, u32)> {
                assert!(seen.unbroken(ssrc));
                seen.frames(ssrc).iter().map(|f| open(Codec::H264, &pylon_e2ee::Source::webcam(), &f.data)).map(|(plain, info)| (which(&plain).1, info.counter)).collect()
            };
            // What was not sent took no counter either.
            assert_eq!(sealed(small), vec![(0, 500), (2, 502), (4, 503), (6, 504), (8, 505), (10, 507)]);
            assert_eq!(sealed(large), vec![(1, 501), (9, 506), (11, 508)]);
        }

        #[test]
        fn shedding_the_large_layer_asks_the_source_for_a_key_frame_at_once() {
            let mut call = Call::open(camera(), Layers::Two);
            let (go, shown, source) = Pairs::new();
            call.engine.start(source).unwrap();
            go.send(1).unwrap();
            let small = call.ssrc(0);
            call.until("first picture", |seen| seen.ends(small) == 1);
            shown.key.store(false, Ordering::Relaxed);
            call.engine.set_layers(LayerCaps { large_bps: None, ..BOTH }).unwrap();
            soon("key frame requested on shed", || shown.key.load(Ordering::Relaxed));
            call.close();
        }

        #[test]
        fn a_key_frame_asked_for_on_either_layer_or_by_the_host_is_made_of_both() {
            let mut call = Call::open(camera(), Layers::Two);
            let (small, large) = (call.ssrc(0), call.ssrc(1));
            let (go, shown, source) = Pairs::new();
            call.engine.start(source).unwrap();
            let mut pictures = 0;
            let mut more = |count: u32| {
                go.send(count).unwrap();
                pictures += count as usize;
                call.until("the pictures let go", |seen| seen.ends(small) == pictures && seen.ends(large) == pictures);
            };
            more(3);
            for (kind, asked) in [(KeyframeRequestKind::Pli, KeyFrameKind::Pli), (KeyframeRequestKind::Fir, KeyFrameKind::Fir)] {
                for ssrc in [small, large] {
                    call.on_node(move |rtc| rtc.direct_api().stream_rx(&ssrc.into()).unwrap().request_keyframe(kind));
                    call.event(|e| *e == Event::KeyFrameRequest(asked));
                    soon("the source asked", || shown.key.load(Ordering::Relaxed));
                    more(3);
                }
            }
            call.engine.request_key_frame().unwrap();
            soon("the source asked", || shown.key.load(Ordering::Relaxed));
            more(3);
            // The requests counted are those on both layers.
            let stats = call.stats(|stats| stats.plis + stats.firs >= 4);
            assert_eq!((stats.plis, stats.firs), (2, 2));
            call.close();
            let keys: Vec<(u32, u8)> = shown.pushed.lock().unwrap().iter().filter(|p| p.key).map(|p| (p.pair, p.layer)).collect();
            assert_eq!(keys, [0, 3, 6, 9, 12, 15].into_iter().flat_map(|pair| [(pair, 0), (pair, 1)]).collect::<Vec<_>>());
        }

        #[test]
        fn a_shed_camera_sustains_the_rate_it_seeks_above_its_cap_and_not_while_paused() {
            let mut call = Call::open(OpenParams { video: VideoParams { start_bitrate: 1_100_000, max_bitrate: 2_800_000, codec: VideoCodec::H264 }, ..camera() }, Layers::Two);
            let (_go, shown, source) = Pairs::new();
            call.engine.start(source).unwrap();
            // The split of the start, 0.9 of it.
            soon("the first split", || *shown.rates.lock().unwrap() == [Some(300_000), Some(690_000)]);
            call.engine.set_layers(LayerCaps { small_bps: 300_000, large_bps: None, seek_bps: 1_700_000 }).unwrap();
            let stats = call.stats(|stats| stats.sustain_bitrate_bps > 0);
            assert_eq!((stats.sustain_bitrate_bps, stats.target_bitrate_bps), (1_700_000, 300_000));
            assert_eq!(*shown.rates.lock().unwrap(), [Some(300_000), None]);
            call.engine.set_paused(true).unwrap();
            call.stats(|stats| stats.sustain_bitrate_bps == 0);
            call.engine.set_paused(false).unwrap();
            call.stats(|stats| stats.sustain_bitrate_bps == 1_700_000);
            // With the large layer back nothing is sought, whatever the caps still say.
            call.engine.set_layers(LayerCaps { seek_bps: 1_700_000, ..BOTH }).unwrap();
            let stats = call.stats(|stats| stats.sustain_bitrate_bps == 0);
            assert_eq!(stats.target_bitrate_bps, 990_000);
            call.close();
        }

        #[test]
        fn a_shed_cameras_estimate_grows_to_room_for_the_large_layer_only_once_it_seeks() {
            // In the clear: the made-up video is no H264 that could be sealed.
            let slow = VideoParams { start_bitrate: 300_000, max_bitrate: 2_800_000, codec: VideoCodec::H264 };
            let mut call = Call::open(OpenParams { e2ee: None, video: slow, ..camera() }, Layers::Two);
            call.on_node(|rtc| rtc.direct_api().enable_twcc_feedback());
            let shed = LayerCaps { small_bps: 300_000, large_bps: None, seek_bps: 0 };
            call.engine.set_layers(shed).unwrap();
            call.engine.start(Box::new(crate::SyntheticSource::new(15).unwrap())).unwrap();
            // On a link without a limit the small layer alone shows nothing of it.
            for _ in 0..3 {
                let estimate = call.stats(|_| true).bandwidth_estimate_bps;
                assert!(estimate.is_none_or(|estimate| estimate < 1_000_000), "{estimate:?}");
            }
            call.engine.set_layers(LayerCaps { seek_bps: 1_700_000, ..shed }).unwrap();
            call.stats(|stats| stats.bandwidth_estimate_bps.is_some_and(|estimate| estimate >= 1_700_000));
            call.close();
        }

        #[test]
        fn an_engine_outside_a_call_refuses_what_only_a_call_asks_for() {
            let (mut engine, _, events) = Engine::open(OpenParams { audio: None, ..share() }).unwrap();
            let refused = Err(Error::InvalidState("not opened in a call"));
            let ice = json!({ "usernameFragment": "u", "password": "p", "iceLite": true });
            assert_eq!(engine.restart_ice(&ice, ICE_RESTART_LIMIT), refused);
            assert_eq!(engine.set_paused(true), refused);
            engine.start(Feeder::new().1).unwrap();
            assert_eq!(engine.replace_source(Feeder::new().1), refused);
            assert_eq!(engine.add_audio(AudioParams::default()).map(drop), refused);
            engine.close();
            assert_eq!(events.iter().last(), Some(Event::Closed(CloseReason::Requested)));
        }

        #[test]
        fn an_engine_in_a_call_is_not_opened_without_frame_encryption() {
            for layers in [Layers::One, Layers::Two] {
                let refused = open_in_call(OpenParams { e2ee: None, ..share() }, layers).err();
                assert_eq!(refused, Some(Error::InvalidState("an engine in a call is opened with frame encryption")));
            }
        }

        #[test]
        fn an_engine_outside_a_call_ends_with_its_source() {
            for (order, message) in [(Order::Fail("the encoder stopped"), "source: the encoder stopped"), (Order::End, "source: ended")] {
                let mut session = Session::open(share(), &[100]);
                let (feeder, source) = Feeder::new();
                session.engine.start(source).unwrap();
                feeder.send(0, &[true]);
                session.next();
                feeder.order(order);
                let events: Vec<Event> = session.events.iter().collect();
                assert_eq!(events[events.len() - 2..], [Event::Error { message: message.into(), fatal: true }, Event::Closed(CloseReason::Error)]);
                session.close();
            }
        }
    }
}
