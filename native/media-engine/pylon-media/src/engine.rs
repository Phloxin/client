// One sending session: str0m in RTP mode through the direct API on a transport thread of its
// own, fed by a `Source` on a second thread and, with audio, an `AudioSource` on a third.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use pylon_e2ee::{Codec, Encryptor, FrameError};
use serde::Serialize;
use serde_json::Value;
use str0m::{
    Candidate, Event as RtcEvent, Input, Output, Rtc, IceConnectionState,
    bwe::{Bitrate, BweKind},
    change::DirectApi,
    config::Fingerprint,
    format::{Codec as RtpCodec, CodecConfig, FormatParams},
    ice::IceCreds,
    media::{Frequency, KeyframeRequestKind, MediaKind, Mid},
    net::{Protocol, Receive, Transmit},
    rtp::{Extension, ExtensionMap, ExtensionSerializer, ExtensionValues, RtpWrite, SeqNo, Ssrc},
    stats::MediaEgressStats,
};

use crate::{
    AudioParams, E2eeParams, Error, KEY_LEN, OpenParams, Opened, VideoCodec,
    audio::{AudioControl, AudioSource, EncodedAudioFrame, SAMPLE_RATE, audio_frame_channel},
    av1::{self, DEPENDENCY_DESCRIPTOR_URI, DependencyDescriptor},
    h264::{self, PAYLOAD_LIMIT},
    params,
    source::{EncodedFrame, Source, SourceControl, frame_channel},
    wire::{self, AUDIO_MID, AudioWire, Format, MID, RemoteTransport, Wire},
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
const STATS_INTERVAL: Duration = Duration::from_secs(1);
/// The longest the I/O loop sleeps.
const MAX_SLEEP: Duration = Duration::from_micros(200);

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
struct AudioRtpClock {
    next: u32,
    /// The timestamp, capture time and samples of the frame sent last.
    last: Option<(u32, Instant, u32)>,
    /// Frames were dropped since the frame sent last.
    resync: bool,
}

impl AudioRtpClock {
    fn new(base: u32) -> Self {
        AudioRtpClock { next: base, last: None, resync: false }
    }

    /// A frame after the last sent was dropped.
    fn dropped(&mut self) {
        self.resync = true;
    }

    /// The RTP timestamp and the marker bit of the next frame sent.
    fn stamp(&mut self, capture: Instant, samples: u32, discontinuity: bool) -> (u32, bool) {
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
struct Encryption {
    encryptor: Encryptor,
    video: pylon_e2ee::Source,
    /// Stream audio with the video's stream key, while the audio is on.
    audio: Option<pylon_e2ee::Source>,
}

impl Encryption {
    /// The video's encryption as `e2ee` sets it, without audio.
    fn new(e2ee: &E2eeParams) -> Result<Self, Error> {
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
    fn seal_audio(&mut self, packet: &[u8]) -> Option<Result<Vec<u8>, FrameError>> {
        let binding = self.audio.as_ref()?;
        Some(self.encryptor.encrypt(Codec::Opus, binding, packet))
    }
}

/// The audio's place on the transport, from what the open asked for: the router's Opus and the
/// binding the audio is sealed with. An error is the `audio_error` of the open.
fn open_audio(caps: &Value, video: &Wire, asked: AudioParams, e2ee: Option<&E2eeParams>) -> Result<(AudioWire, Option<pylon_e2ee::Source>), Error> {
    asked.check()?;
    let audio = AudioWire::from_router_capabilities(caps, asked.bitrate, asked.ptime_ms)?;
    audio.check_extensions(video)?;
    let binding = e2ee.map(|e2ee| e2ee.source.to_stream_audio()).transpose()?;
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
    SetMaxBitrate(u64),
    DropMedia(u64),
    /// Fails the audio as its source would, with the message.
    FailAudio(String),
    /// The stream preview on (with its tap) or off.
    StreamPreview(Option<PreviewTap>),
    /// Ends the stream and declares the next in the wire's codec, answering its RTP parameters.
    SetCodec(Wire, Numbers, Sender<Value>),
    /// The host's source for the new stream exists: its frames may go.
    StartStream,
    Close,
}

/// One sending session.
pub struct Engine {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
    encrypted: bool,
    started: bool,
    /// Whether the open gave the audio RTP parameters, and whether its source was given.
    audio: bool,
    audio_started: bool,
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
fn session_cname() -> Result<String, Error> {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).map_err(|e| Error::Io(format!("random: {e}")))?;
    Ok(bytes.iter().map(|b| CHARS[*b as usize % CHARS.len()] as char).collect())
}

/// SSRCs, first sequence number and timestamp base for one stream.
struct Numbers {
    ssrc: u32,
    rtx_ssrc: u32,
    seq: u64,
    rtp_base: u32,
}

impl Numbers {
    fn pick() -> Result<Self, Error> {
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

/// Declares the video media on `mid` and its stream with `numbers`' SSRCs.
fn declare_stream(api: &mut DirectApi<'_>, mid: Mid, numbers: &Numbers) {
    api.declare_media(mid, MediaKind::Video);
    api.declare_stream_tx(Ssrc::from(numbers.ssrc), Some(Ssrc::from(numbers.rtx_ssrc)), mid, None);
}

/// Registers `wire`'s codec and its RTX with str0m.
fn add_codec(config: &mut CodecConfig, wire: &Wire) {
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
fn add_opus(config: &mut CodecConfig, audio: &AudioWire) {
    let format = FormatParams { stereo: Some(true), use_inband_fec: Some(true), use_dtx: Some(false), ..Default::default() };
    config.add_config(audio.pt.into(), None, RtpCodec::Opus, Frequency::FORTY_EIGHT_KHZ, Some(2), format);
}

/// The local address that reaches `remote`.
fn local_address_for(remote: SocketAddr) -> Result<IpAddr, Error> {
    // Connecting a throwaway UDP socket picks the route and sends nothing.
    let unspecified: IpAddr = match remote {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let probe = UdpSocket::bind(SocketAddr::new(unspecified, 0)).map_err(|e| Error::io("bind", e))?;
    probe.connect(remote).map_err(|e| Error::io(&format!("route to {remote}"), e))?;
    Ok(probe.local_addr().map_err(|e| Error::io("local address", e))?.ip())
}

impl Engine {
    /// Binds the socket and starts ICE and DTLS toward the node's transport.
    pub fn open(params: OpenParams) -> Result<(Engine, Opened, Receiver<Event>), Error> {
        let opened_at = Instant::now();
        let wire = Wire::from_router_capabilities(&params.router_rtp_capabilities, params.video.codec)?;
        let remote = RemoteTransport::from_json(&params.transport)?;
        params.video.check()?;
        let mut encryption = params.e2ee.as_ref().map(Encryption::new).transpose()?;
        let numbers = Numbers::pick()?;
        let cname = session_cname()?;
        // The audio asked for, if `open` can tell at once that it can be sent. Otherwise why not:
        // the video opens without it.
        let (audio, audio_error) = match params.audio.map(|asked| open_audio(&params.router_rtp_capabilities, &wire, asked, params.e2ee.as_ref())) {
            None => (None, None),
            Some(Ok((audio, binding))) => {
                if let Some(encryption) = &mut encryption {
                    encryption.audio = binding;
                }
                let numbers = loop {
                    let audio_numbers = Numbers::pick()?;
                    if ![numbers.ssrc, numbers.rtx_ssrc].contains(&audio_numbers.ssrc) {
                        break audio_numbers;
                    }
                };
                (Some((audio, numbers)), None)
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

        let local_ip = local_address_for(remote.candidate)?;
        let socket = UdpSocket::bind(SocketAddr::new(local_ip, 0)).map_err(|e| Error::io("bind", e))?;
        socket.set_nonblocking(true).map_err(|e| Error::io("non-blocking socket", e))?;
        let local = socket.local_addr().map_err(|e| Error::io("local address", e))?;
        let local_candidate = Candidate::host(local, "udp").map_err(|e| Error::invalid(format!("local candidate {local}: {e}")))?;
        let remote_candidate = Candidate::host(remote.candidate, "udp")
            .map_err(|e| Error::invalid(format!("remote candidate {}: {e}", remote.candidate)))?;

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
        let mut config = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_rtp_mode(true)
            .clear_codecs()
            .set_extension_map(exts)
            .enable_bwe(Some(start))
            .set_stats_interval(Some(STATS_INTERVAL));
        for wire in &wires {
            add_codec(config.codec_config(), wire);
        }
        if let Some((audio, _)) = &audio {
            add_opus(config.codec_config(), audio);
        }
        let payload_types = wires.iter().map(|wire| wire.pt).collect();
        let mut rtc = config.build(Instant::now());
        rtc.add_local_candidate(local_candidate);
        rtc.add_remote_candidate(remote_candidate);

        let dtls_parameters = {
            let mut api = rtc.direct_api();
            // The node is ICE-lite, so the engine controls. It is also the DTLS client.
            api.set_ice_controlling(true);
            api.set_remote_ice_credentials(IceCreds {
                ufrag: remote.ufrag.clone(),
                pass: remote.pass.clone(),
            });
            api.set_remote_fingerprint(Fingerprint {
                hash_func: "sha-256".into(),
                bytes: remote.fingerprint.clone(),
            });
            api.start_dtls(true).map_err(|e| Error::invalid(format!("start DTLS: {e}")))?;

            declare_stream(&mut api, MID.into(), &numbers);
            // Audio is unpaced in str0m: its packets go ahead of the video's queue.
            if let Some((_, audio_numbers)) = &audio {
                api.declare_media(AUDIO_MID.into(), MediaKind::Audio);
                api.declare_stream_tx(Ssrc::from(audio_numbers.ssrc), None, AUDIO_MID.into(), None);
            }

            let fingerprint = api.local_dtls_fingerprint();
            wire::dtls_parameters(&fingerprint.hash_func, &fingerprint.bytes)
        };
        let (floor, ceiling) = estimator_bitrates(0, max.as_u64(), audio.as_ref().map(|(audio, _)| audio));
        rtc.bwe().set_bitrate(floor, ceiling);

        let opened = Opened {
            dtls_parameters,
            rtp_parameters: wire.rtp_parameters(MID, numbers.ssrc, numbers.rtx_ssrc, &cname),
            audio_rtp_parameters: audio.as_ref().map(|(audio, numbers)| audio.rtp_parameters(numbers.ssrc, &cname)),
            audio_error,
        };

        if let Some((audio, audio_numbers)) = &audio {
            tracing::info!(pt = audio.pt, ssrc = audio_numbers.ssrc, first_seq = audio_numbers.seq, bitrate = audio.bitrate, ptime_ms = audio.ptime_ms, "audio open");
        }
        let encrypted = encryption.is_some();
        tracing::info!(
            local = %local,
            remote = %remote.candidate,
            pt = wire.pt,
            rtx_pt = wire.rtx_pt,
            ssrc = numbers.ssrc,
            rtx_ssrc = numbers.rtx_ssrc,
            first_seq = numbers.seq,
            encrypted,
            start_bps = start.as_u64(),
            max_bps = max.as_u64(),
            codec = wire.codec.name(),
            "engine open"
        );

        let (commands, command_rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let control = Arc::new(SourceControl::default());
        let reserve = audio_reserve(audio.as_ref().map(|(audio, _)| audio));
        control.set_target_bitrate(target(start.as_u64().saturating_sub(reserve), max.as_u64()));
        // The ladder steps up only to sizes the maximum carries.
        control.set_max_bitrate(max.as_u64());
        let opened_with_audio = audio.is_some();
        let audio = audio.map(|(wire, numbers)| AudioSend::new(wire, &numbers, opened_at));
        let transport = Transport {
            rtc,
            socket,
            local,
            cname,
            audio,
            ended_audio_thread: None,
            wire,
            stream: 0,
            mid: MID.into(),
            waiting: None,
            stream_began: None,
            ssrc: Ssrc::from(numbers.ssrc),
            seq: numbers.seq,
            rtp_clock: RtpClock::new(numbers.rtp_base),
            frame_number: 0,
            encryption,
            commands: command_rx,
            events,
            control,
            pending_source: None,
            source_thread: None,
            frames: None,
            source_dropped: Arc::new(AtomicU64::new(0)),
            opened_at,
            connected: false,
            next_stats: opened_at,
            drop_media: 0,
            start: start.as_u64(),
            max: max.as_u64(),
            estimate: None,
            stats: Stats::default(),
            queue: QueueSample::default(),
            queue_max: QueueSample::default(),
            encrypt_errors_logged: Vec::new(),
            last_send: None,
            send_intervals: Vec::new(),
            stream_preview: None,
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
                audio: opened_with_audio,
                audio_started: false,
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

    /// Starts the audio from `source` once the transport is connected. Once per engine, and only
    /// when the open gave audio RTP parameters. A source that cannot start or stops later ends the
    /// audio alone, with `Event::AudioFailed`.
    pub fn start_audio(&mut self, source: Box<dyn AudioSource>) -> Result<(), Error> {
        if !self.audio {
            return Err(Error::InvalidState("opened without audio"));
        }
        if self.audio_started {
            return Err(Error::InvalidState("audio already started"));
        }
        self.send(Command::StartAudio(source))?;
        self.audio_started = true;
        Ok(())
    }

    /// Replaces the frame key, for the video and the audio alike. The kid and the counter carry on.
    pub fn set_key(&self, format: u8, epoch: u8, key: [u8; KEY_LEN]) -> Result<(), Error> {
        if !self.encrypted {
            return Err(Error::InvalidState("opened without E2EE, there is no key to replace"));
        }
        self.send(Command::SetKey(params::format(format)?, epoch, key))
    }

    /// Caps the target bitrate and what the estimator probes for.
    pub fn set_max_bitrate(&self, bps: u64) -> Result<(), Error> {
        params::check_bitrate(bps)?;
        self.send(Command::SetMaxBitrate(bps))
    }

    /// Test hook: drops the next `count` media packets on their way to the socket.
    pub fn drop_media_packets(&self, count: u64) -> Result<(), Error> {
        self.send(Command::DropMedia(count))
    }

    /// Test hook: fails the audio with `message` as its source failing would, whatever the source:
    /// `Event::AudioFailed`, its media gone, the video going on. Nothing when it has ended already.
    pub fn fail_audio(&self, message: impl Into<String>) -> Result<(), Error> {
        if !self.audio {
            return Err(Error::InvalidState("opened without audio"));
        }
        self.send(Command::FailAudio(message.into()))
    }

    /// Hands every frame sent from the next key frame on to `tap` in the clear, before
    /// encryption, or stops that with `None`. Turning it on, again too, asks the
    /// source for a key frame.
    pub fn set_stream_preview(&self, tap: Option<PreviewTap>) -> Result<(), Error> {
        self.send(Command::StreamPreview(tap))
    }

    /// Stops the engine and waits for its threads.
    pub fn close(&mut self) {
        let _ = self.commands.send(Command::Close);
        if let Some(thread) = self.thread.take() {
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

/// The audio on the transport, from an open with audio until the audio ends.
struct AudioSend {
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
    fn new(wire: AudioWire, numbers: &Numbers, now: Instant) -> Self {
        let control = Arc::new(AudioControl::new(wire.bitrate, wire.ptime_ms));
        AudioSend {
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
    } else if report.mid == Mid::from(AUDIO_MID)
        && let (Some(audio), Some(loss)) = (audio, report.loss)
    {
        audio.set_loss_fraction(loss);
    }
}

/// Everything the transport thread owns.
struct Transport {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    /// The session's CNAME, in every RTP parameters handed out.
    cname: String,
    audio: Option<AudioSend>,
    /// The thread of an audio source that ended, joined when the engine closes.
    ended_audio_thread: Option<JoinHandle<()>>,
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
    ssrc: Ssrc,
    seq: u64,
    rtp_clock: RtpClock,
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
    opened_at: Instant,
    connected: bool,
    next_stats: Instant,
    drop_media: u64,
    start: u64,
    max: u64,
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
fn median_max(values: &mut [f64]) -> (Option<f64>, Option<f64>) {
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
        for thread in [self.audio.as_mut().and_then(|audio| audio.thread.take()), self.ended_audio_thread.take()].into_iter().flatten() {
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
            if self.connected && self.pending_source.is_some() {
                self.start_source()?;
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
                return Err(format!("source: {failure}"));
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
            if self.connected && now >= self.next_stats {
                self.emit_stats();
                self.next_stats = (self.next_stats + STATS_INTERVAL).max(now);
            }

            // Audio before video: its packets are small and must not wait behind a key frame.
            if let Some(frame) = self.next_audio_frame() {
                self.send_audio_frame(frame);
                continue;
            }

            // A source that failed just before it ended says why.
            let frame = next_frame(self.frames.as_ref())
                .map_err(|ended| self.control.failure().map_or(ended, |failure| format!("source: {failure}")))?;
            if let Some(frame) = frame {
                self.send_frame(frame)?;
                continue;
            }

            if timeout <= now {
                self.rtc
                    .handle_input(Input::Timeout(now))
                    .map_err(|e| format!("handle_input timeout: {e}"))?;
                continue;
            }

            // The socket is non-blocking and the wait is a sleep, because a socket read timeout
            // is rounded up to a kernel tick. With a tick of 1 ms the pacer fell behind and a
            // queue of over a second built up inside str0m.
            match self.socket.recv_from(&mut buffer) {
                Ok((len, source)) => {
                    // Something that is not STUN, DTLS, RTP or RTCP is not worth stopping for.
                    if let Ok(receive) = Receive::new(Protocol::Udp, source, self.local, &buffer[..len]) {
                        self.rtc
                            .handle_input(Input::Receive(Instant::now(), receive))
                            .map_err(|e| format!("handle_input receive: {e}"))?;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let wait = timeout.saturating_duration_since(now);
                    crate::wait::until(&self.socket, now + wait.min(MAX_SLEEP));
                }
                // An ICMP error from an earlier send. The node may come back, ICE decides. Windows
                // reports a port unreachable as `ConnectionReset` (WSAECONNRESET).
                Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset) => {}
                Err(e) => return Err(format!("socket: {e}")),
            }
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
            Command::SetMaxBitrate(bps) => {
                self.max = bps;
                self.control.set_max_bitrate(bps);
                self.hand_bitrates();
                self.update_target();
                tracing::info!(bps, "max bitrate");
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
            Command::Close => {}
        }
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
        {
            let mut api = self.rtc.direct_api();
            api.remove_media(self.mid);
            declare_stream(&mut api, mid, &numbers);
        }
        let rtp_parameters = wire.rtp_parameters(&mid_text, numbers.ssrc, numbers.rtx_ssrc, &self.cname);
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
        self.ssrc = Ssrc::from(numbers.ssrc);
        self.seq = numbers.seq;
        self.rtp_clock = RtpClock::new(numbers.rtp_base);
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

    /// Ends the audio and nothing else: its source is stopped, its media goes from the transport,
    /// and what it took of the estimate goes back to the video.
    fn audio_failed(&mut self, message: String) {
        let Some(mut audio) = self.audio.take() else {
            return;
        };
        audio.control.stop();
        audio.frames = None;
        // Not joined here: a source stuck in the OS must not hold up the video.
        self.ended_audio_thread = audio.thread.take();
        self.rtc.direct_api().remove_media(AUDIO_MID.into());
        if let Some(encryption) = &mut self.encryption {
            encryption.audio = None;
        }
        tracing::warn!(%message, frames_sent = audio.stats.frames_sent, "audio ended, the video goes on");
        self.emit(Event::AudioFailed { message });
        self.hand_bitrates();
        self.update_target();
    }

    /// Seals and sends one audio packet. One that does not seal is dropped, never sent in the
    /// clear, and the next steps its timestamp by its capture time.
    fn send_audio_frame(&mut self, frame: EncodedAudioFrame) {
        let Some(audio) = &mut self.audio else {
            return;
        };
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

    /// Hands a changed sustain rate to str0m, keeping the desired rate.
    fn follow_sustain(&mut self) {
        if let Some(minimum) = self.sustain.changed(self.control.sustain_bitrate(), self.max) {
            self.hand_bitrates();
            // At debug: the pipeline hands a change on only when it matters.
            tracing::debug!(bps = minimum.as_u64(), "sustain bitrate");
        }
    }

    /// Hands str0m's estimator the sustain rate and the ceiling as they are now.
    fn hand_bitrates(&mut self) {
        let (floor, ceiling) = estimator_bitrates(self.sustain.asked, self.max, self.audio.as_ref().map(|audio| &audio.wire));
        self.rtc.bwe().set_bitrate(floor, ceiling);
    }

    fn update_target(&mut self) {
        let estimate = self.estimate.unwrap_or(self.start);
        // While the audio is on, its bitrate and packet overhead are not the video's to take.
        let reserve = audio_reserve(self.audio.as_ref().map(|audio| &audio.wire));
        self.control.set_target_bitrate(target(estimate.saturating_sub(reserve), self.max));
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
        let _ = self.socket.send_to(data, transmit.destination);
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
                let state = match state {
                    IceConnectionState::New => IceState::New,
                    IceConnectionState::Checking => IceState::Checking,
                    IceConnectionState::Connected => IceState::Connected,
                    IceConnectionState::Completed => IceState::Completed,
                    IceConnectionState::Disconnected => IceState::Disconnected,
                };
                tracing::info!(?state, ms = self.ms_since_open(), "ice");
                self.emit(Event::IceState(state));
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

    /// Reads str0m's send queue (it refreshes its snapshot on every poll), for the source's
    /// backlog rule and the statistics.
    fn sample_queue(&mut self) {
        let reading = self
            .rtc
            .direct_api()
            .stream_tx(&self.ssrc)
            .and_then(|stream| stream.queue_info().map(|q| (q.packet_count() as u64, q.byte_size() as u64)));
        let (packets, bytes) = reading.unwrap_or((0, 0));
        self.queue = QueueSample {
            packets,
            bytes,
            ms: queue_ms(bytes, self.control.target_bitrate()),
        };
        self.queue_max = self.queue_max.max(self.queue);
        self.control.set_queued_bytes(bytes);
    }

    fn emit_stats(&mut self) {
        let mut report = self.control.take_report();
        let (encode_ms_median, encode_ms_max) = median_max(&mut report.encode_ms);
        let mut stats = self.stats.clone();
        stats.codec = self.wire.codec.name();
        stats.ms_since_open = self.ms_since_open();
        stats.frames_dropped_source = self.source_dropped.load(Ordering::Relaxed);
        stats.queued_packets = self.queue.packets;
        stats.queued_packets_max = self.queue_max.packets;
        stats.queued_bytes = self.queue.bytes;
        stats.queued_bytes_max = self.queue_max.bytes;
        stats.queued_ms_max = self.queue_max.ms;
        stats.bandwidth_estimate_bps = self.estimate;
        stats.target_bitrate_bps = self.control.target_bitrate();
        stats.sustain_bitrate_bps = estimator_bitrates(self.sustain.asked, self.max, self.audio.as_ref().map(|audio| &audio.wire)).0.as_u64();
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
        self.emit(Event::Stats(stats));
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
        let codec = match self.wire.codec {
            VideoCodec::H264 | VideoCodec::H264High => Codec::H264,
            VideoCodec::Av1 => Codec::Av1,
        };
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
        let wanted = self.stream_preview.as_ref().is_some_and(|preview| preview.wants(frame.key));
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
        let rtp_time = self.rtp_clock.at(frame.capture_time);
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
        let stream = api.stream_tx(&self.ssrc).ok_or("the declared stream is gone")?;
        for (index, payload) in payloads.into_iter().enumerate() {
            let mut write = RtpWrite::new(pt, SeqNo::from(self.seq), rtp_time, wallclock, payload)
                .marker(index == last)
                .nackable(true);
            if let Some(descriptor) = descriptors.get(index) {
                let mut ext_vals = ExtensionValues::default();
                ext_vals.user_values.set(DependencyDescriptorBytes(descriptor.to_bytes()));
                write = write.ext_vals(ext_vals);
            }
            stream.write_rtp(write);
            self.seq += 1;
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
mod tests {
    use super::*;
    use crate::{E2eeParams, FileSource, SourceBinding, VideoParams};
    use serde_json::json;
    use std::sync::atomic::AtomicBool;
    use str0m::rtp::RtpPacket;

    fn params() -> OpenParams {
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
    fn router_with_high() -> Value {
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

    /// A stand-in for the node on loopback: an ICE-lite str0m in RTP mode with the router's two
    /// H264 entries and the media of mids 0 and 1, and with its Opus, if it has one, the audio's
    /// mid. The DTLS server. Its transport parameters as the node sends them.
    fn loopback_node(caps: &Value) -> (Rtc, UdpSocket, Value) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        let wires: Vec<Wire> = [VideoCodec::H264, VideoCodec::H264High].map(|codec| Wire::from_router_capabilities(caps, codec).unwrap()).into();
        let mut exts = ExtensionMap::empty();
        exts.set(wires[0].mid_id, Extension::RtpMid);
        exts.set(wires[0].abs_send_time_id, Extension::AbsoluteSendTime);
        exts.set(wires[0].twcc_id, Extension::TransportSequenceNumber);
        let mut config = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_rtp_mode(true)
            .set_ice_lite(true)
            .clear_codecs()
            .set_extension_map(exts);
        for wire in &wires {
            add_codec(config.codec_config(), wire);
        }
        let audio = AudioWire::from_router_capabilities(caps, 128_000, 20).ok();
        if let Some(audio) = &audio {
            add_opus(config.codec_config(), audio);
        }
        let mut rtc = config.build(Instant::now());
        rtc.add_local_candidate(Candidate::host(address, "udp").unwrap());
        let (credentials, fingerprint) = {
            let mut api = rtc.direct_api();
            api.set_ice_controlling(false);
            for mid in ["0", "1"] {
                api.declare_media(mid.into(), MediaKind::Video);
            }
            if audio.is_some() {
                api.declare_media(AUDIO_MID.into(), MediaKind::Audio);
            }
            (api.local_ice_credentials(), api.local_dtls_fingerprint().clone())
        };
        let fingerprint = fingerprint.bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
        let transport = json!({
            "id": "loopback",
            "ice_parameters": { "usernameFragment": credentials.ufrag, "password": credentials.pass, "iceLite": true },
            "ice_candidates": [{ "foundation": "udpcandidate", "priority": 1, "address": "127.0.0.1", "port": address.port(), "type": "host", "protocol": "udp" }],
            "dtls_parameters": { "role": "auto", "fingerprints": [{ "algorithm": "sha-256", "value": fingerprint }] },
        });
        (rtc, socket, transport)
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
        socket.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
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

    /// The sender's ufrag in a STUN binding request's USERNAME (`receiver:sender`).
    fn stun_remote_ufrag(packet: &[u8]) -> Option<String> {
        if packet.len() < 20 || packet[..2] != [0x00, 0x01] || packet[4..8] != [0x21, 0x12, 0xa4, 0x42] {
            return None;
        }
        let mut at = 20;
        while at + 4 <= packet.len() {
            let kind = u16::from_be_bytes([packet[at], packet[at + 1]]);
            let len = u16::from_be_bytes([packet[at + 2], packet[at + 3]]) as usize;
            let value = packet.get(at + 4..at + 4 + len)?;
            if kind == 0x0006 {
                let text = std::str::from_utf8(value).ok()?;
                return text.split_once(':').map(|(_, sender)| sender.to_string());
            }
            at += 4 + len.div_ceil(4) * 4;
        }
        None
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
    fn targets() {
        assert_eq!(target(10_000_000, 8_000_000), 8_000_000);
        assert_eq!(target(1_500_000, 8_000_000), 1_350_000);
        assert_eq!(target(u64::MAX, 8_000_000), 8_000_000);
    }

    #[test]
    fn a_source_gone_from_its_channel_has_ended() {
        assert!(matches!(next_frame(None), Ok(None)));
        let (sink, frames, _) = frame_channel(2);
        assert!(matches!(next_frame(Some(&frames)), Ok(None)));
        sink.push(EncodedFrame { data: vec![1], key: true, capture_time: Instant::now(), stream: 0 }).unwrap();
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
    fn stream_e2ee() -> E2eeParams {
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
                let frame = EncodedAudioFrame { data: n.to_be_bytes().to_vec(), capture_time: at, samples: 960, silence: false, discontinuity: false };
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
    struct Numbered {
        packets: Vec<Vec<u8>>,
    }

    impl Numbered {
        /// `count` packets: Opus with the `audio` feature, the packet's number without it.
        fn new(count: usize) -> Self {
            #[cfg(feature = "audio")]
            let packets = audio_packets(count);
            #[cfg(not(feature = "audio"))]
            let packets = (0..count as u32).map(|n| n.to_be_bytes().to_vec()).collect();
            Numbered { packets }
        }

        /// Which packet `plain` is.
        fn number_of(&self, plain: &[u8]) -> Option<usize> {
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
                let frame = EncodedAudioFrame { data: data.clone(), capture_time: at, samples: 960, silence: false, discontinuity: false };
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
    struct Packet {
        pt: u8,
        ssrc: u32,
        mid: Option<String>,
        seq: u16,
        timestamp: u32,
        marker: bool,
        payload: Vec<u8>,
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
    struct Session {
        engine: Engine,
        opened: Opened,
        events: Receiver<Event>,
        packets: Receiver<Packet>,
        stop: Arc<AtomicBool>,
        node: JoinHandle<()>,
    }

    impl Session {
        fn open(mut params: OpenParams, pts: &'static [u8]) -> Session {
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

        fn next(&self) -> Packet {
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
        fn close(mut self) -> Vec<Event> {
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
}
