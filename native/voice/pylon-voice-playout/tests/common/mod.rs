// A simulated call for the playout: speech from the client's TTS clips, encoded by libopus as
// Chromium encodes a microphone, sent as RTP by a sender that may be late, carried by a seeded
// network with jitter, loss, duplicates and route changes, and pulled by a simulated device that
// pulls each block a lead before it is heard. Shared by the tests and the measurement example.
#![allow(dead_code)]

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, VecDeque},
    ffi::c_int,
    path::PathBuf,
    ptr::NonNull,
    time::{Duration, Instant},
};

use opusic_sys as sys;
use pylon_voice_playout::{
    FrameEvent, FrameKind, OpusDecoder, Packet, PlayoutConfig, PlayoutStats, PlayoutStream,
};

pub mod stall;

pub const RATE: usize = 48_000;
pub const FRAME: usize = 960;

// ---- Random numbers --------------------------------------------------------------------------

/// splitmix64: small, seeded, the same everywhere.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.uniform()
    }

    pub fn normal(&mut self) -> f64 {
        let u1 = self.uniform().max(1e-300);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    pub fn exponential(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.uniform()).ln()
    }

    pub fn chance(&mut self, p: f64) -> bool {
        self.uniform() < p
    }
}

// ---- Speech ----------------------------------------------------------------------------------

fn tts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../src/renderer/src/assets/soundpacks/tts")
}

/// A 16 bit PCM WAV as mono samples at 48 kHz (channels averaged, other rates resampled by
/// linear interpolation, which is enough for a jitter buffer's test signal).
fn read_wav(path: &PathBuf) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(&bytes[0..4], b"RIFF");
    let mut at = 12;
    let (mut channels, mut rate, mut bits) = (0usize, 0usize, 0usize);
    let mut data = &bytes[0..0];
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + len).min(bytes.len())];
        if id == b"fmt " {
            channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap()) as usize;
            bits = u16::from_le_bytes([body[14], body[15]]) as usize;
        } else if id == b"data" {
            data = body;
        }
        at += 8 + len + (len & 1);
    }
    assert_eq!(bits, 16, "{}", path.display());
    let mono: Vec<f32> = data
        .chunks_exact(2 * channels)
        .map(|frame| {
            frame
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| i16::from_le_bytes(*s) as f32 / 32768.0)
                .sum::<f32>()
                / channels as f32
        })
        .collect();
    if rate == RATE {
        return mono;
    }
    let out_len = mono.len() * RATE / rate;
    (0..out_len)
        .map(|i| {
            let x = i as f64 * rate as f64 / RATE as f64;
            let j = x.floor() as usize;
            let f = (x - j as f64) as f32;
            let a = mono[j.min(mono.len() - 1)];
            let b = mono[(j + 1).min(mono.len() - 1)];
            a + (b - a) * f
        })
        .collect()
}

/// The client's spoken notification clips (the speech ones, not the sound effects).
pub fn speech_clips() -> Vec<Vec<f32>> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(tts_dir())
        .unwrap_or_else(|e| panic!("{}: {e}", tts_dir().display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.ends_with(".wav")
                && !name.starts_with("activity_card")
                && !name.starts_with("chat_message")
        })
        .collect();
    names.sort();
    let clips: Vec<Vec<f32>> = names
        .iter()
        .map(read_wav)
        .filter(|clip| clip.len() > RATE * 3 / 4)
        .collect();
    assert!(clips.len() >= 20, "speech clips: {}", clips.len());
    clips
}

/// What a talker sends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    /// The clips in a seeded order with pauses between (mostly short, some long), over a
    /// -65 dBFS noise floor like a quiet room after noise suppression.
    Speech,
    /// The clips with their own leading and trailing silence cut, back to back without a pause,
    /// over a -50 dBFS noise floor (a noisy room: no frame is quiet enough to count as silence):
    /// speech that never stops.
    ContinuousSpeech,
    /// `continuous_voice`: a buzz that never pauses.
    Buzz,
    /// A steady sine, -20 dBFS RMS.
    Tone { hz: f64 },
    /// `Music`: chords, a bass line and a hi-hat, never silent.
    Music,
}

impl Source {
    /// Whether it ever pauses: the sources that do not give silence nothing to work with.
    pub fn pauses(&self) -> bool {
        *self == Source::Speech
    }
}

/// Endless sound from a `Source`.
pub struct Talker {
    source: Source,
    buzz: Buzz,
    tone_phase: f64,
    music: Music,
    clips: Vec<Vec<f32>>,
    rng: Rng,
    clip: usize,
    at: usize,
    pause: usize,
}

impl Talker {
    pub fn new(clips: Vec<Vec<f32>>, seed: u64) -> Self {
        Self::with_source(Source::Speech, clips, seed)
    }

    /// `continuous_voice`, endless.
    pub fn continuous() -> Self {
        Self::with_source(Source::Buzz, Vec::new(), 0)
    }

    pub fn with_source(source: Source, clips: Vec<Vec<f32>>, seed: u64) -> Self {
        let clips = if source == Source::ContinuousSpeech {
            clips.into_iter().map(trim_silence).collect()
        } else {
            clips
        };
        let mut rng = Rng::new(seed);
        let clip = if clips.is_empty() {
            0
        } else {
            (rng.next_u64() % clips.len() as u64) as usize
        };
        Talker {
            source,
            buzz: Buzz::default(),
            tone_phase: 0.0,
            music: Music::new(seed),
            clips,
            rng,
            clip,
            at: 0,
            pause: 0,
        }
    }

    pub fn frame(&mut self, out: &mut [f32]) {
        match self.source {
            Source::Buzz => out.iter_mut().for_each(|s| *s = self.buzz.next()),
            Source::Tone { hz } => {
                let amplitude = 10f64.powf(-20.0 / 20.0) * 2f64.sqrt();
                for s in out.iter_mut() {
                    *s = (self.tone_phase.sin() * amplitude) as f32;
                    self.tone_phase = (self.tone_phase + std::f64::consts::TAU * hz / RATE as f64)
                        % std::f64::consts::TAU;
                }
            }
            Source::Music => out.iter_mut().for_each(|s| *s = self.music.next()),
            Source::Speech | Source::ContinuousSpeech => self.speech(out),
        }
    }

    fn speech(&mut self, out: &mut [f32]) {
        let floor = if self.source == Source::ContinuousSpeech {
            -50.0
        } else {
            -65.0
        };
        let noise = 10f32.powf(floor / 20.0) * 3f32.sqrt();
        for s in out.iter_mut() {
            let voice = if self.pause > 0 {
                self.pause -= 1;
                0.0
            } else {
                let clip = &self.clips[self.clip];
                let v = clip[self.at];
                self.at += 1;
                if self.at == clip.len() {
                    self.at = 0;
                    self.clip = (self.rng.next_u64() % self.clips.len() as u64) as usize;
                    let seconds = if self.rng.chance(0.3) {
                        self.rng.range(1.0, 3.0)
                    } else {
                        self.rng.range(0.15, 0.8)
                    };
                    if self.source == Source::Speech {
                        self.pause = (seconds * RATE as f64) as usize;
                    }
                }
                v
            };
            *s = voice + noise * (self.rng.uniform() as f32 * 2.0 - 1.0);
        }
    }
}

// ---- Opus as Chromium sends it ---------------------------------------------------------------

/// libopus set up as WebRTC sets it for a microphone: mono, VOIP, 32 kb/s, complexity 9, 20 ms,
/// in-band FEC for an expected 10 % loss, DTX on or off.
pub struct Encoder {
    raw: NonNull<sys::OpusEncoder>,
    out: Vec<u8>,
}

impl Encoder {
    pub fn new(dtx: bool) -> Self {
        Self::with_channels(dtx, 1)
    }

    pub fn with_channels(dtx: bool, channels: usize) -> Self {
        let mut error: c_int = 0;
        // SAFETY: libopus allocates the state; `error` is written.
        let raw = unsafe {
            sys::opus_encoder_create(
                RATE as i32,
                channels as c_int,
                sys::OPUS_APPLICATION_VOIP,
                &mut error,
            )
        };
        assert_eq!(error, sys::OPUS_OK);
        let encoder = Encoder {
            raw: NonNull::new(raw).unwrap(),
            out: vec![0; 1500],
        };
        for (request, value) in [
            (sys::OPUS_SET_BITRATE_REQUEST, 32_000 * channels as c_int),
            (sys::OPUS_SET_COMPLEXITY_REQUEST, 9),
            (sys::OPUS_SET_INBAND_FEC_REQUEST, 1),
            (sys::OPUS_SET_PACKET_LOSS_PERC_REQUEST, 10),
            (sys::OPUS_SET_DTX_REQUEST, c_int::from(dtx)),
            (
                sys::OPUS_SET_MAX_BANDWIDTH_REQUEST,
                sys::OPUS_BANDWIDTH_FULLBAND,
            ),
        ] {
            // SAFETY: a setter request with its integer argument on a live encoder.
            let code = unsafe { sys::opus_encoder_ctl(encoder.raw.as_ptr(), request, value) };
            assert_eq!(code, sys::OPUS_OK);
        }
        encoder
    }

    /// One 20 ms frame (interleaved when stereo) to one packet.
    pub fn encode(&mut self, pcm: &[f32], samples: usize) -> Vec<u8> {
        // SAFETY: `pcm` holds `samples` per channel, `out` 1500 bytes.
        let len = unsafe {
            sys::opus_encode_float(
                self.raw.as_ptr(),
                pcm.as_ptr(),
                samples as c_int,
                self.out.as_mut_ptr(),
                1500,
            )
        };
        assert!(len > 0, "opus encode: {len}");
        self.out[..len as usize].to_vec()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create, destroyed once.
        unsafe { sys::opus_encoder_destroy(self.raw.as_ptr()) };
    }
}

/// An RTP packet as sent.
#[derive(Clone, Debug)]
pub struct Sent {
    /// The frame it carries, counted from the first.
    pub frame: u64,
    pub seq: u64,
    pub timestamp: u32,
    pub marker: bool,
    pub payload: Vec<u8>,
}

impl Sent {
    pub fn packet(&self) -> Packet<'_> {
        Packet {
            seq: self.seq,
            timestamp: self.timestamp,
            marker: self.marker,
            payload: &self.payload,
        }
    }
}

/// The first sequence number and timestamp: both wrap within the first seconds.
pub const FIRST_SEQ: u64 = 65_536 - 200;
pub const FIRST_TS: u32 = u32::MAX - 10 * RATE as u32;

/// Talker, encoder and RTP sender: WebRTC's DTX rule (a packet of at most two bytes is sent
/// once, the ones after it not), the marker on the first packet after a gap. Keeps the clean
/// decode of what it sends, frame by frame, as the reference.
pub struct Sender {
    talker: Talker,
    encoder: Encoder,
    reference: OpusDecoder,
    frame: u64,
    seq: u64,
    in_dtx: bool,
    gap: bool,
    pcm: Vec<f32>,
    decoded: Vec<f32>,
    /// The source frame and the clean decode's left channel for the last frame made.
    pub last_source: Vec<f32>,
    pub last_reference: Vec<f32>,
}

impl Sender {
    pub fn new(clips: Vec<Vec<f32>>, dtx: bool, seed: u64) -> Self {
        Self::with_talker(Talker::new(clips, seed), dtx)
    }

    pub fn with_talker(talker: Talker, dtx: bool) -> Self {
        Sender {
            talker,
            encoder: Encoder::new(dtx),
            reference: OpusDecoder::new().unwrap(),
            frame: 0,
            seq: FIRST_SEQ,
            in_dtx: false,
            gap: false,
            pcm: vec![0.0; FRAME],
            decoded: vec![0.0; FRAME * 2],
            last_source: vec![0.0; FRAME],
            last_reference: vec![0.0; FRAME],
        }
    }

    /// The next frame: its packet when one is sent.
    pub fn next(&mut self) -> Option<Sent> {
        self.talker.frame(&mut self.pcm);
        self.last_source.copy_from_slice(&self.pcm);
        let payload = self.encoder.encode(&self.pcm, FRAME);
        let frame = self.frame;
        self.frame += 1;
        let dtx = payload.len() <= 2;
        let send = !(dtx && self.in_dtx);
        self.in_dtx = dtx;
        if send {
            self.reference.decode(&payload, &mut self.decoded).unwrap();
        } else {
            self.reference.conceal(&mut self.decoded).unwrap();
        }
        for (r, pair) in self.last_reference.iter_mut().zip(self.decoded.chunks(2)) {
            *r = pair[0];
        }
        if !send {
            self.gap = true;
            return None;
        }
        let sent = Sent {
            frame,
            seq: self.seq,
            timestamp: FIRST_TS.wrapping_add((frame * FRAME as u64) as u32),
            marker: std::mem::take(&mut self.gap),
            payload,
        };
        self.seq += 1;
        Some(sent)
    }

    pub fn frames(&self) -> u64 {
        self.frame
    }
}

/// `seconds` of sent packets and the reference (left channel) of every frame.
pub fn encode_talk(seconds: f64, dtx: bool, seed: u64) -> (Vec<Sent>, Vec<f32>) {
    let mut sender = Sender::new(speech_clips(), dtx, seed);
    let frames = (seconds * 50.0) as usize;
    let mut sent = Vec::new();
    let mut reference = Vec::with_capacity(frames * FRAME);
    for _ in 0..frames {
        if let Some(packet) = sender.next() {
            sent.push(packet);
        }
        reference.extend_from_slice(&sender.last_reference);
    }
    (sent, reference)
}

// ---- Network ---------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub enum Jitter {
    /// |N(0, sigma)|.
    HalfNormal { sigma_ms: f64 },
    /// Lognormal (sigma 1 in log space, so heavy tailed) with this standard deviation.
    LogNormal { sd_ms: f64 },
    /// Lognormal, and at random times (mean interval) the path stalls for `spike_ms`: packets
    /// sent during a stall all arrive at its end.
    Spiky {
        sd_ms: f64,
        spike_ms: f64,
        mean_interval_s: f64,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum Loss {
    None,
    Random(f64),
    /// Gilbert-Elliott: every packet in the bad state is lost, none in the good one.
    Bursty {
        loss: f64,
        mean_burst: f64,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Network {
    pub base_ms: f64,
    pub jitter: Jitter,
    pub loss: Loss,
    pub duplicate: f64,
}

impl Network {
    pub fn clean() -> Self {
        Network {
            base_ms: 20.0,
            jitter: Jitter::HalfNormal { sigma_ms: 2.0 },
            loss: Loss::None,
            duplicate: 0.0,
        }
    }
}

/// A route change: packets that leave from `from_ms` until `to_ms` take `extra_ms` longer.
#[derive(Clone, Copy, Debug)]
pub struct RouteChange {
    pub from_ms: f64,
    pub to_ms: f64,
    pub extra_ms: f64,
}

/// A busy sender: each packet leaves up to `jitter_ms` either side of when it is due (uniform),
/// and at random times (exponential, `stall_mean_interval_s` apart) the sender stalls for
/// `stall_ms`: the packets due during a stall all leave at its end.
#[derive(Clone, Copy, Debug)]
pub struct SenderTiming {
    pub jitter_ms: f64,
    pub stall_ms: f64,
    pub stall_mean_interval_s: f64,
}

pub struct Path {
    network: Network,
    rng: Rng,
    bad: bool,
    spike_at_ms: f64,
    route: Option<RouteChange>,
    sender: Option<SenderTiming>,
    /// The sender's own draws, so a path without a busy sender draws what it always did.
    sender_rng: Rng,
    stall_at_ms: f64,
}

impl Path {
    pub fn new(network: Network, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let spike_at_ms = match network.jitter {
            Jitter::Spiky {
                mean_interval_s, ..
            } => rng.exponential(mean_interval_s * 1000.0),
            _ => f64::INFINITY,
        };
        Path {
            network,
            rng,
            bad: false,
            spike_at_ms,
            route: None,
            sender: None,
            sender_rng: Rng::new(seed ^ 0x5E4D),
            stall_at_ms: f64::INFINITY,
        }
    }

    pub fn with_route_change(mut self, route: Option<RouteChange>) -> Self {
        self.route = route;
        self
    }

    pub fn with_sender_timing(mut self, sender: Option<SenderTiming>) -> Self {
        self.sender = sender;
        self.stall_at_ms = sender.map_or(f64::INFINITY, |sender| {
            self.sender_rng
                .exponential(sender.stall_mean_interval_s * 1000.0)
        });
        self
    }

    /// When a packet due at `due_ms` leaves the sender.
    fn depart(&mut self, due_ms: f64) -> f64 {
        let Some(sender) = self.sender else {
            return due_ms;
        };
        while due_ms > self.stall_at_ms + sender.stall_ms {
            self.stall_at_ms += sender.stall_ms
                + self
                    .sender_rng
                    .exponential(sender.stall_mean_interval_s * 1000.0);
        }
        let leaves = if due_ms >= self.stall_at_ms {
            self.stall_at_ms + sender.stall_ms
        } else {
            due_ms
        };
        leaves + self.sender_rng.range(-sender.jitter_ms, sender.jitter_ms)
    }

    /// The route's extra delay for a packet leaving at `leaves_ms`.
    fn route_extra(&self, leaves_ms: f64) -> f64 {
        self.route
            .filter(|route| leaves_ms >= route.from_ms && leaves_ms < route.to_ms)
            .map_or(0.0, |route| route.extra_ms)
    }

    fn lognormal(&mut self, sd_ms: f64) -> f64 {
        // sigma 1: sd = mean * sqrt(e - 1).
        let mean = sd_ms / (std::f64::consts::E - 1.0).sqrt();
        let mu = mean.ln() - 0.5;
        (mu + self.rng.normal()).exp()
    }

    /// The arrival times (ms) of a packet due to leave at `due_ms`: none when lost, two when
    /// duplicated.
    pub fn carry(&mut self, due_ms: f64, out: &mut Vec<f64>) {
        out.clear();
        let sent_ms = self.depart(due_ms);
        let base_ms = self.network.base_ms + self.route_extra(sent_ms);
        let lost = match self.network.loss {
            Loss::None => false,
            Loss::Random(p) => self.rng.chance(p),
            Loss::Bursty { loss, mean_burst } => {
                let leave_bad = 1.0 / mean_burst;
                let enter_bad = loss / (1.0 - loss) * leave_bad;
                self.bad = if self.bad {
                    !self.rng.chance(leave_bad)
                } else {
                    self.rng.chance(enter_bad)
                };
                self.bad
            }
        };
        if lost {
            return;
        }
        let copies = if self.rng.chance(self.network.duplicate) {
            2
        } else {
            1
        };
        for _ in 0..copies {
            let jitter = match self.network.jitter {
                Jitter::HalfNormal { sigma_ms } => (self.rng.normal() * sigma_ms).abs(),
                Jitter::LogNormal { sd_ms } => self.lognormal(sd_ms),
                Jitter::Spiky {
                    sd_ms,
                    spike_ms,
                    mean_interval_s,
                } => {
                    while sent_ms > self.spike_at_ms + spike_ms {
                        self.spike_at_ms +=
                            spike_ms + self.rng.exponential(mean_interval_s * 1000.0);
                    }
                    let stall = if sent_ms >= self.spike_at_ms {
                        self.spike_at_ms + spike_ms - sent_ms
                    } else {
                        0.0
                    };
                    self.lognormal(sd_ms) + stall
                }
            };
            out.push(sent_ms + base_ms + jitter);
        }
    }
}

// ---- Spectra ---------------------------------------------------------------------------------

/// In-place radix-2 FFT of `re` + i `im` (length a power of two).
pub fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = -std::f64::consts::TAU / len as f64;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (s, c) = (angle * k as f64).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * c - im[b] * s;
                let ti = re[b] * s + im[b] * c;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

/// Frame by frame comparisons against the clean decode.
pub struct Quality {
    re: Vec<f64>,
    im: Vec<f64>,
    spectrum: Vec<f64>,
    window: Vec<f64>,
    pub lsd_sum: f64,
    pub snr_sum: f64,
    pub frames: u64,
}

/// Bins up to 8 kHz of a 1024 point FFT at 48 kHz: the wideband speech band.
const LSD_BINS: usize = 171;

impl Default for Quality {
    fn default() -> Self {
        Self::new()
    }
}

impl Quality {
    pub fn new() -> Self {
        Quality {
            re: vec![0.0; 1024],
            im: vec![0.0; 1024],
            spectrum: vec![0.0; LSD_BINS],
            window: (0..FRAME)
                .map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / FRAME as f64).cos())
                .collect(),
            lsd_sum: 0.0,
            snr_sum: 0.0,
            frames: 0,
        }
    }

    fn power(&mut self, x: &[f32], offset: usize) {
        self.re.fill(0.0);
        self.im.fill(0.0);
        for (i, s) in x.iter().enumerate() {
            self.re[i] = *s as f64 * self.window[offset + i];
        }
        fft(&mut self.re, &mut self.im);
    }

    /// The power spectrum (0 to 8 kHz) of one frame, or its tail from `offset`, into `out`.
    pub fn spectrum(&mut self, x: &[f32], offset: usize, out: &mut [f64]) {
        self.power(x, offset);
        for (k, p) in out.iter_mut().enumerate().take(LSD_BINS) {
            *p = self.re[k] * self.re[k] + self.im[k] * self.im[k];
        }
    }

    /// Log spectral distance in dB over 0 to 8 kHz with a floor 60 dB under the reference's
    /// strongest bin.
    pub fn log_spectral_distance(reference: &[f64], output: &[f64]) -> f64 {
        let floor = reference.iter().cloned().fold(0.0, f64::max) * 1e-6 + 1e-20;
        let mut sum = 0.0;
        for k in 1..LSD_BINS {
            let d = 10.0 * ((reference[k] + floor) / (output[k] + floor)).log10();
            sum += d * d;
        }
        (sum / (LSD_BINS - 1) as f64).sqrt()
    }

    /// Adds one frame (or its tail from `from`): log spectral distance, and segmental SNR clamped
    /// to -10..35 dB.
    pub fn add(&mut self, reference: &[f32], output: &[f32]) {
        let offset = FRAME - reference.len();
        let mut spectrum = std::mem::take(&mut self.spectrum);
        let mut out = vec![0.0; LSD_BINS];
        self.spectrum(reference, offset, &mut spectrum);
        self.spectrum(output, offset, &mut out);
        self.lsd_sum += Self::log_spectral_distance(&spectrum, &out);
        self.spectrum = spectrum;
        let signal: f64 = reference.iter().map(|s| (*s as f64).powi(2)).sum();
        let noise: f64 = reference
            .iter()
            .zip(output)
            .map(|(r, o)| (*r as f64 - *o as f64).powi(2))
            .sum();
        self.snr_sum += (10.0 * (signal / noise.max(1e-20)).log10()).clamp(-10.0, 35.0);
        self.frames += 1;
    }

    pub fn lsd(&self) -> f64 {
        self.lsd_sum / self.frames.max(1) as f64
    }

    pub fn seg_snr(&self) -> f64 {
        self.snr_sum / self.frames.max(1) as f64
    }
}

pub fn rms_dbfs(x: &[f32]) -> f64 {
    let ms = x.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64;
    10.0 * ms.max(1e-20).log10()
}

// ---- A whole call ----------------------------------------------------------------------------

/// A stall from `at_ms` for `duration_ms`: what arrives meanwhile is read at its end, all at
/// once. With `receiver` the receiving process stalled, the device's pulls with it: nothing is
/// pulled meanwhile and the first pull after it comes `duration_ms` late. Without, the network
/// held the packets and the device went on pulling.
#[derive(Clone, Copy, Debug)]
pub struct ReceiverStall {
    pub at_ms: f64,
    pub duration_ms: f64,
    pub receiver: bool,
}

#[derive(Clone, Debug)]
pub struct Scenario {
    pub name: String,
    pub network: Network,
    pub seconds: f64,
    pub dtx: bool,
    /// The sender's clock against the device's, in parts per million (positive: faster).
    pub sender_ppm: f64,
    pub pull_frames: usize,
    pub seed: u64,
    pub source: Source,
    /// How long before a block is heard the device pulls it: its period (`pull_frames`) and the
    /// buffer it keeps beyond that.
    pub device_lead_ms: f64,
    pub route_change: Option<RouteChange>,
    pub sender_timing: Option<SenderTiming>,
    pub receiver_stall: Option<ReceiverStall>,
}

impl Scenario {
    /// Talk with pauses over `network` for `seconds`, pulled in 10 ms blocks.
    pub fn talk(name: &str, network: Network, seconds: f64, dtx: bool) -> Self {
        Scenario {
            name: name.to_owned(),
            network,
            seconds,
            dtx,
            sender_ppm: 0.0,
            pull_frames: 480,
            seed: 11,
            source: Source::Speech,
            device_lead_ms: DEVICE_LEAD_MS,
            route_change: None,
            sender_timing: None,
            receiver_stall: None,
        }
    }
}

/// A device pulling 10 ms blocks with 10 ms more buffered: each block is pulled 20 ms before it
/// is heard.
pub const DEVICE_LEAD_MS: f64 = 20.0;

/// A jitter buffer the call runs through: this crate's stream, or another implementation behind
/// the same calls (the measurement example runs the `neteq` crate this way).
pub trait Playout {
    fn insert(&mut self, sent: &Sent, arrival: Instant);
    /// Fills `out` (interleaved stereo) with what plays from `play`, pulled at `now` on the clock
    /// the arrival times were read from.
    fn pull(&mut self, out: &mut [f32], play: Instant, now: Instant);
    fn next_event(&mut self) -> Option<FrameEvent>;
    fn stats(&self) -> PlayoutStats;
}

impl Playout for PlayoutStream {
    fn insert(&mut self, sent: &Sent, arrival: Instant) {
        PlayoutStream::insert(self, sent.packet(), arrival);
    }

    fn pull(&mut self, out: &mut [f32], play: Instant, now: Instant) {
        PlayoutStream::pull(self, out, play, now);
    }

    fn next_event(&mut self) -> Option<FrameEvent> {
        PlayoutStream::next_event(self)
    }

    fn stats(&self) -> PlayoutStats {
        PlayoutStream::stats(self)
    }
}

/// Whether an event is audio that left the output (not heard).
pub fn not_in_output(kind: FrameKind) -> bool {
    matches!(kind, FrameKind::Dropped | FrameKind::Skipped)
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub stats: PlayoutStats,
    pub delays_ms: Vec<f32>,
    /// Each played frame's delay less the target at the time.
    pub excess_ms: Vec<f32>,
    /// From the moment each played frame was complete at the sender (when it is due to leave) to
    /// the moment its first sample is heard: the sender, the network, the buffer and the device.
    pub ear_delays_ms: Vec<f32>,
    pub max_delay_ms: f32,
    /// Mean delay over the first and the last minute.
    pub first_minute_delay_ms: f32,
    pub last_minute_delay_ms: f32,
    pub quality: QualitySummary,
    pub aligned: AlignedSummary,
    pub tone: Option<ToneSummary>,
    pub recovery: Option<Recovery>,
    pub speech_frames_dropped: u64,
    pub minutes: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct QualitySummary {
    pub lsd_db: f64,
    pub seg_snr_db: f64,
    pub frames: u64,
}

impl Outcome {
    pub fn mean_delay(&self) -> f32 {
        mean(&self.delays_ms)
    }

    pub fn mean_excess(&self) -> f32 {
        mean(&self.excess_ms)
    }

    pub fn mean_ear_delay(&self) -> f32 {
        mean(&self.ear_delays_ms)
    }

    pub fn percentile_ear_delay(&self, p: f64) -> f32 {
        percentile(&self.ear_delays_ms, p)
    }

    pub fn max_ear_delay(&self) -> f32 {
        self.ear_delays_ms.iter().copied().fold(0.0, f32::max)
    }

    pub fn percentile_delay(&self, p: f64) -> f32 {
        percentile(&self.delays_ms, p)
    }
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len().max(1) as f32
}

/// The `p` quantile of `values`, 0 when there are none.
fn percentile(values: &[f32], p: f64) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted
        .get(((sorted.len() as f64 * p) as usize).min(sorted.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0)
}

/// After a receiver stall: how long from its end until the delay was back within 20 ms of the
/// target, and within 20 ms of what it was before the stall.
#[derive(Clone, Copy, Debug, Default)]
pub struct Recovery {
    pub before_ms: f32,
    pub peak_ms: f32,
    pub to_target_ms: Option<f64>,
    pub to_before_ms: Option<f64>,
    /// The mean delay 10 s and 30 s after the stall ended (over a second).
    pub after_10s_ms: f32,
    pub after_30s_ms: f32,
}

/// The clean decode of each frame (left channel) and whether it is sound, kept until played.
struct References {
    frames: VecDeque<(u64, bool, Vec<f32>)>,
}

impl References {
    fn get(&self, frame: u64) -> Option<&(u64, bool, Vec<f32>)> {
        let first = self.frames.front()?.0;
        self.frames.get(frame.checked_sub(first)? as usize)
    }

    /// The clean decode from sample `from` (counted from the first frame) for `len` samples,
    /// when all of it is still kept.
    fn span(&self, from: i64, len: usize, out: &mut Vec<f32>) -> bool {
        out.clear();
        if from < 0 {
            return false;
        }
        let mut at = from as u64;
        let end = at + len as u64;
        while at < end {
            let frame = at / FRAME as u64;
            let Some((_, _, samples)) = self.get(frame) else {
                return false;
            };
            let into = (at - frame * FRAME as u64) as usize;
            let take = (FRAME - into).min((end - at) as usize);
            out.extend_from_slice(&samples[into..into + take]);
            at += take as u64;
        }
        true
    }
}

/// From when a played frame was complete at the sender to when its first sample is heard, for a
/// frame on the sender's timeline: the frame holding the event's first sample is complete
/// `frame_ms` after the one before, and output position p is pulled at p / 48 ms and heard
/// `lead_ms` after that.
fn ear_delay(event: &FrameEvent, frame_ms: f64, lead_ms: f64) -> Option<f32> {
    let offset = event.timestamp? - FIRST_TS as i64;
    let offset = u64::try_from(offset).ok()?;
    let frame = offset / FRAME as u64;
    let into = offset - frame * FRAME as u64;
    let frame_start = event.position.checked_sub(into)?;
    let heard_ms = frame_start as f64 * 1000.0 / RATE as f64 + lead_ms;
    let sent_ms = (frame + 1) as f64 * frame_ms;
    Some((heard_ms - sent_ms) as f32)
}

/// Runs one call through this crate's stream and measures it.
pub fn run(scenario: &Scenario, config: PlayoutConfig, clips: Vec<Vec<f32>>) -> Outcome {
    run_with(scenario, PlayoutStream::new(config).unwrap(), clips)
}

/// Runs one call through `stream` and measures it. Sound frames are those whose clean decode
/// is louder than -40 dBFS.
pub fn run_with(scenario: &Scenario, mut stream: impl Playout, clips: Vec<Vec<f32>>) -> Outcome {
    let talker = Talker::with_source(scenario.source, clips, scenario.seed);
    let mut sender = Sender::with_talker(talker, scenario.dtx);
    let mut path = Path::new(
        scenario.network,
        scenario.seed.wrapping_mul(31).wrapping_add(7),
    )
    .with_route_change(scenario.route_change)
    .with_sender_timing(scenario.sender_timing);
    let start = Instant::now();
    let at = |ms: f64| start + Duration::from_nanos((ms * 1e6) as u64);
    let frame_ms = 20.0 / (1.0 + scenario.sender_ppm * 1e-6);
    let total_frames = (scenario.seconds * 50.0) as u64;

    // Packets in flight by arrival time (ns), then send order.
    let mut flight: BinaryHeap<Reverse<(u64, u64, usize)>> = BinaryHeap::new();
    let mut packets: Vec<Option<Sent>> = Vec::new();
    let mut free: Vec<usize> = Vec::new();
    let mut arrivals = Vec::new();
    let mut order = 0u64;
    let mut references = References {
        frames: VecDeque::new(),
    };

    let mut out = vec![0f32; scenario.pull_frames * 2];
    // The output's left channel, by position, for the frames not yet compared.
    let mut played: VecDeque<f32> = VecDeque::new();
    let mut played_from = 0u64;
    let mut pending = VecDeque::new();
    let mut quality = Quality::new();
    let mut aligned = Aligned::new();
    let mut tone = match scenario.source {
        Source::Tone { hz } => Some(ToneWatch::new(hz)),
        _ => None,
    };
    let mut decoded_seen = 0u64;
    let mut outcome = Outcome::default();
    // (time ms, delay, target) of each played frame.
    let mut timeline: Vec<(f64, f32, f32)> = Vec::new();
    let mut window = Vec::new();

    let mut pulled = 0u64;
    // Time the device did not pull (a receiver stall): pulls after it come that much later.
    let mut gap_ms = 0.0;
    // Until the last packet is sent: a faster sender finishes early.
    let end_ms = (scenario.seconds * 1000.0).min(total_frames as f64 * frame_ms);
    loop {
        let mut now_ms = pulled as f64 * 1000.0 / RATE as f64 + gap_ms;
        if let Some(stall) = scenario.receiver_stall
            && stall.receiver
            && gap_ms == 0.0
            && now_ms >= stall.at_ms
        {
            gap_ms = stall.duration_ms;
            now_ms += gap_ms;
        }
        if now_ms > end_ms {
            break;
        }
        // Everything sent by now, so everything that can have arrived.
        while sender.frames() < total_frames && (sender.frames() + 1) as f64 * frame_ms <= now_ms {
            let sent_ms = (sender.frames() + 1) as f64 * frame_ms;
            let frame = sender.frames();
            let packet = sender.next();
            let sound = rms_dbfs(&sender.last_reference) > -40.0;
            references
                .frames
                .push_back((frame, sound, sender.last_reference.clone()));
            if let Some(packet) = packet {
                path.carry(sent_ms, &mut arrivals);
                for arrival in &arrivals {
                    let mut arrival = *arrival;
                    if let Some(stall) = scenario.receiver_stall
                        && arrival >= stall.at_ms
                        && arrival < stall.at_ms + stall.duration_ms
                    {
                        arrival = stall.at_ms + stall.duration_ms;
                    }
                    let slot = free.pop().unwrap_or_else(|| {
                        packets.push(None);
                        packets.len() - 1
                    });
                    packets[slot] = Some(packet.clone());
                    flight.push(Reverse(((arrival * 1e6) as u64, order, slot)));
                    order += 1;
                }
            }
        }
        while let Some(Reverse((arrival_ns, _, slot))) = flight.peek().copied() {
            if arrival_ns as f64 / 1e6 > now_ms {
                break;
            }
            flight.pop();
            let packet = packets[slot].take().unwrap();
            free.push(slot);
            stream.insert(&packet, start + Duration::from_nanos(arrival_ns));
        }
        stream.pull(&mut out, at(now_ms), at(now_ms));
        played.extend(out.chunks(2).map(|pair| pair[0]));
        pulled += scenario.pull_frames as u64;
        let target = stream.stats().target_delay_ms;

        while let Some(event) = stream.next_event() {
            if let Some(delay) = event.delay_ms
                && !not_in_output(event.kind)
            {
                outcome.delays_ms.push(delay);
                outcome.excess_ms.push(delay - target);
                outcome.max_delay_ms = outcome.max_delay_ms.max(delay);
                timeline.push((now_ms, delay, target));
                if let Some(ear) = ear_delay(&event, frame_ms, scenario.device_lead_ms + gap_ms) {
                    outcome.ear_delays_ms.push(ear);
                }
            }
            if let Some(tone) = tone.as_mut() {
                tone.note(&event);
            }
            pending.push_back(event);
        }
        if let Some(tone) = tone.as_mut() {
            tone.analyse(&played, played_from, pulled);
        }
        while let Some(event) = pending.front().copied() {
            // Held until 20 ms of output from its start are out, for the aligned comparison.
            let needed = event.position + (event.samples as u64).max(FRAME as u64);
            if !not_in_output(event.kind) && needed > pulled {
                break;
            }
            pending.pop_front();
            let Some(ts) = event.timestamp else { continue };
            let offset = ts - FIRST_TS as i64;
            if offset < 0 {
                continue;
            }
            let frame = offset as u64 / FRAME as u64;
            let Some((_, sound, reference)) = references.get(frame) else {
                continue;
            };
            if !sound {
                continue;
            }
            if not_in_output(event.kind) {
                if event.kind == FrameKind::Dropped {
                    outcome.speech_frames_dropped += 1;
                }
                continue;
            }
            let start = (event.position - played_from) as usize;
            // The aligned comparison: every scaled frame, a sample of the others.
            let scaled = matches!(event.kind, FrameKind::Accelerated | FrameKind::Expanded);
            let unscaled = event.kind == FrameKind::Decoded;
            if unscaled {
                decoded_seen += 1;
            }
            if scaled || (unscaled && decoded_seen.is_multiple_of(5)) {
                let output: Vec<f32> = played.range(start..start + FRAME).copied().collect();
                let search = ALIGN_SEARCH as i64;
                if references.span(offset - search, FRAME + 2 * ALIGN_SEARCH, &mut window) {
                    aligned.add(event.kind, &output, &window);
                }
            }
            if offset % FRAME as i64 != 0 || event.samples as usize != FRAME || !unscaled {
                continue;
            }
            let from = event.spliced as usize;
            let output: Vec<f32> = played.range(start + from..start + FRAME).copied().collect();
            quality.add(&reference[from..], &output);
        }
        // Forget output and references nothing can refer to any more.
        let keep_from = pending
            .front()
            .map_or(pulled, |event| event.position.min(pulled));
        while played_from < keep_from.saturating_sub(RATE as u64) {
            played.pop_front();
            played_from += 1;
        }
        let oldest_needed = sender.frames().saturating_sub(60 * 50 / 4);
        while references
            .frames
            .front()
            .is_some_and(|(frame, _, _)| *frame < oldest_needed)
        {
            references.frames.pop_front();
        }
    }
    outcome.stats = stream.stats();
    outcome.minutes = scenario.seconds / 60.0;
    outcome.quality = QualitySummary {
        lsd_db: quality.lsd(),
        seg_snr_db: quality.seg_snr(),
        frames: quality.frames,
    };
    outcome.aligned = aligned.summary();
    outcome.tone = tone.map(|tone| tone.summary());
    let mean_over = |from: f64, to: f64| {
        let v: Vec<f32> = timeline
            .iter()
            .filter(|(t, _, _)| *t >= from && *t < to)
            .map(|(_, d, _)| *d)
            .collect();
        mean(&v)
    };
    let last = scenario.seconds * 1000.0;
    outcome.first_minute_delay_ms = mean_over(0.0, 60_000.0);
    outcome.last_minute_delay_ms = mean_over(last - 60_000.0, last);
    if let Some(stall) = scenario.receiver_stall {
        let end = stall.at_ms + stall.duration_ms;
        let before = mean_over(stall.at_ms - 10_000.0, stall.at_ms);
        // From the first frame of the late audio on (a stream that concealed the stall and then
        // dropped what came late may never play it).
        let after: Vec<&(f64, f32, f32)> = timeline
            .iter()
            .filter(|(t, _, _)| *t >= end)
            .skip_while(|(_, d, _)| *d < before + 100.0)
            .collect();
        outcome.recovery = Some(Recovery {
            before_ms: before,
            peak_ms: after.iter().map(|(_, d, _)| *d).fold(0.0, f32::max),
            to_target_ms: if after.is_empty() {
                Some(0.0)
            } else {
                after
                    .iter()
                    .find(|(_, d, target)| *d <= target + 20.0)
                    .map(|(t, _, _)| t - end)
            },
            to_before_ms: if after.is_empty() {
                Some(0.0)
            } else {
                after
                    .iter()
                    .find(|(_, d, _)| *d <= before + 20.0)
                    .map(|(t, _, _)| t - end)
            },
            after_10s_ms: mean_over(end + 9_500.0, end + 10_500.0),
            after_30s_ms: mean_over(end + 29_500.0, end + 30_500.0),
        });
    }
    outcome
}

// ---- Quality of time-scaled audio ------------------------------------------------------------

/// How far either way the aligned comparison looks for an output frame's best match: 10 ms.
pub const ALIGN_SEARCH: usize = 480;
/// Its step: 0.5 ms.
const ALIGN_STEP: usize = 24;

/// A time-scaled frame cannot be compared with the clean decode sample by sample: after a period
/// is taken out or repeated, the output is a few milliseconds ahead of or behind it. The aligned
/// comparison takes 20 ms of output from where a frame starts and finds, among the clean decode's
/// 20 ms windows from 10 ms before to 10 ms after the frame's own timestamp (every 0.5 ms), the
/// one with the least log spectral distance (0 to 8 kHz, as `Quality`). What is left is how far
/// the scaled audio's spectrum is from the nearest stretch of the original: smearing at a seam,
/// a doubled or missing transient, or warble. The same measure over unscaled frames is the floor
/// it is read against (the search finds the true alignment there, so it is the codec and
/// concealment alone).
pub struct Aligned {
    quality: Quality,
    reference: Vec<f64>,
    output: Vec<f64>,
    /// (sum, count) per kind: unscaled, accelerated, expanded.
    sums: [(f64, u64); 3],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AlignedSummary {
    pub unscaled_db: f64,
    pub unscaled_frames: u64,
    pub accelerated_db: f64,
    pub accelerated_frames: u64,
    pub expanded_db: f64,
    pub expanded_frames: u64,
}

impl Default for Aligned {
    fn default() -> Self {
        Self::new()
    }
}

impl Aligned {
    pub fn new() -> Self {
        Aligned {
            quality: Quality::new(),
            reference: vec![0.0; LSD_BINS],
            output: vec![0.0; LSD_BINS],
            sums: [(0.0, 0); 3],
        }
    }

    /// The least log spectral distance between `output` (one frame) and a frame of `window`
    /// (the clean decode from `ALIGN_SEARCH` before the frame's timestamp to as much after).
    pub fn best_distance(&mut self, output: &[f32], window: &[f32]) -> f64 {
        self.quality.spectrum(output, 0, &mut self.output);
        let mut best = f64::MAX;
        let mut shift = 0;
        while shift + FRAME <= window.len() {
            self.quality
                .spectrum(&window[shift..shift + FRAME], 0, &mut self.reference);
            best = best.min(Quality::log_spectral_distance(
                &self.reference,
                &self.output,
            ));
            shift += ALIGN_STEP;
        }
        best
    }

    pub fn add(&mut self, kind: FrameKind, output: &[f32], window: &[f32]) {
        let index = match kind {
            FrameKind::Decoded => 0,
            FrameKind::Accelerated => 1,
            FrameKind::Expanded => 2,
            _ => return,
        };
        let d = self.best_distance(output, window);
        self.sums[index].0 += d;
        self.sums[index].1 += 1;
    }

    pub fn summary(&self) -> AlignedSummary {
        let m = |(sum, n): (f64, u64)| if n == 0 { f64::NAN } else { sum / n as f64 };
        AlignedSummary {
            unscaled_db: m(self.sums[0]),
            unscaled_frames: self.sums[0].1,
            accelerated_db: m(self.sums[1]),
            accelerated_frames: self.sums[1].1,
            expanded_db: m(self.sums[2]),
            expanded_frames: self.sums[2].1,
        }
    }
}

// ---- A steady tone's pitch ---------------------------------------------------------------------

/// The analysis window for a tone's pitch: 8192 samples (170 ms, 5.9 Hz a bin).
pub const TONE_WINDOW: usize = 8192;
const TONE_HOP: usize = 4096;

/// A tone's spectral peak and what lies beside it, over one window: the peak's frequency
/// (parabolic interpolation over log magnitudes) and its deviation from `hz` in cents, and the
/// power more than 4 bins (23 Hz) from the peak against the power within, in dB: warble and
/// clicks at a seam spread power into sidebands.
pub fn tone_metrics(samples: &[f32], hz: f64) -> (f64, f64) {
    let n = samples.len().next_power_of_two();
    let mut re = vec![0.0; n];
    let mut im = vec![0.0; n];
    let len = samples.len();
    for (i, s) in samples.iter().enumerate() {
        let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / len as f64).cos();
        re[i] = *s as f64 * w;
    }
    fft(&mut re, &mut im);
    let power: Vec<f64> = (0..n / 2).map(|k| re[k] * re[k] + im[k] * im[k]).collect();
    let peak = (1..n / 2 - 1)
        .max_by(|&a, &b| power[a].total_cmp(&power[b]))
        .unwrap();
    let (a, b, c) = (
        power[peak - 1].max(1e-30).ln(),
        power[peak].max(1e-30).ln(),
        power[peak + 1].max(1e-30).ln(),
    );
    let delta = 0.5 * (a - c) / (a - 2.0 * b + c);
    let freq = (peak as f64 + delta) * RATE as f64 / n as f64;
    let cents = 1200.0 * (freq / hz).log2();
    let main: f64 = power[peak.saturating_sub(4)..=(peak + 4).min(n / 2 - 1)]
        .iter()
        .sum();
    let total: f64 = power[1..].iter().sum();
    (
        cents,
        10.0 * ((total - main).max(1e-30) / main.max(1e-30)).log10(),
    )
}

/// Watches a tone's output window by window, telling the windows with a scaled frame (or a
/// skip) in them from those of plain decoded audio.
pub struct ToneWatch {
    hz: f64,
    next: u64,
    /// Output positions of scaled frames and of anything that is not plain decoding.
    scaled: VecDeque<u64>,
    impaired: VecDeque<u64>,
    stats: [ToneStats; 2],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ToneStats {
    pub windows: u64,
    pub mean_abs_cents: f64,
    pub max_abs_cents: f64,
    pub mean_sideband_db: f64,
    pub max_sideband_db: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ToneSummary {
    pub unscaled: ToneStats,
    pub scaled: ToneStats,
}

impl ToneWatch {
    pub fn new(hz: f64) -> Self {
        ToneWatch {
            hz,
            next: TONE_WINDOW as u64,
            scaled: VecDeque::new(),
            impaired: VecDeque::new(),
            stats: [ToneStats {
                max_sideband_db: f64::MIN,
                ..ToneStats::default()
            }; 2],
        }
    }

    pub fn note(&mut self, event: &FrameEvent) {
        match event.kind {
            FrameKind::Accelerated
            | FrameKind::Expanded
            | FrameKind::Skipped
            | FrameKind::Dropped => self.scaled.push_back(event.position),
            FrameKind::Decoded => {}
            _ => self.impaired.push_back(event.position),
        }
    }

    pub fn analyse(&mut self, played: &VecDeque<f32>, played_from: u64, pulled: u64) {
        while self.next <= pulled {
            let end = self.next;
            let start = end - TONE_WINDOW as u64;
            self.next += TONE_HOP as u64;
            for list in [&mut self.scaled, &mut self.impaired] {
                while list.front().is_some_and(|p| *p + (FRAME as u64) < start) {
                    list.pop_front();
                }
            }
            let inside = |list: &VecDeque<u64>| list.iter().any(|p| *p >= start && *p < end);
            if inside(&self.impaired) || start < played_from {
                continue;
            }
            let from = (start - played_from) as usize;
            let window: Vec<f32> = played.range(from..from + TONE_WINDOW).copied().collect();
            if rms_dbfs(&window) < -40.0 {
                continue;
            }
            let (cents, sideband) = tone_metrics(&window, self.hz);
            let stats = &mut self.stats[usize::from(inside(&self.scaled))];
            stats.windows += 1;
            stats.mean_abs_cents += cents.abs();
            stats.max_abs_cents = stats.max_abs_cents.max(cents.abs());
            stats.mean_sideband_db += sideband;
            stats.max_sideband_db = stats.max_sideband_db.max(sideband);
        }
    }

    pub fn summary(&self) -> ToneSummary {
        let done = |s: ToneStats| ToneStats {
            mean_abs_cents: s.mean_abs_cents / s.windows.max(1) as f64,
            mean_sideband_db: s.mean_sideband_db / s.windows.max(1) as f64,
            ..s
        };
        ToneSummary {
            unscaled: done(self.stats[0]),
            scaled: done(self.stats[1]),
        }
    }
}

// ---- Hand-made calls -------------------------------------------------------------------------

/// A voice that never pauses: a 120 Hz buzz with its harmonics falling off, its loudness
/// swinging between -26 and -14 dBFS four times a second. Never silent, so only dropping speech
/// can shorten its delay.
pub fn continuous_voice(seconds: f64) -> Vec<f32> {
    let mut buzz = Buzz::default();
    (0..(seconds * RATE as f64) as usize)
        .map(|_| buzz.next())
        .collect()
}

#[derive(Default)]
pub struct Buzz {
    n: u64,
    phase: f64,
}

impl Buzz {
    fn next(&mut self) -> f32 {
        let t = self.n as f64 / RATE as f64;
        self.n += 1;
        let f0 = 120.0 + 15.0 * (std::f64::consts::TAU * 0.7 * t).sin();
        self.phase = (self.phase + std::f64::consts::TAU * f0 / RATE as f64)
            % (std::f64::consts::TAU * 1000.0);
        let buzz: f64 = (1..=12)
            .map(|h| (self.phase * h as f64).sin() / h as f64)
            .sum();
        let envelope = 0.12 + 0.08 * (std::f64::consts::TAU * 4.0 * t).sin();
        (buzz * envelope * 0.5) as f32
    }
}

/// `pcm` (mono, 48 kHz) encoded and sent as `Sender` would, with the clean decode.
pub fn encode_pcm(pcm: &[f32], dtx: bool) -> (Vec<Sent>, Vec<f32>) {
    let mut encoder = Encoder::new(dtx);
    let mut reference = OpusDecoder::new().unwrap();
    let mut decoded = vec![0f32; FRAME * 2];
    let mut sent = Vec::new();
    let mut clean = Vec::with_capacity(pcm.len());
    let (mut seq, mut in_dtx, mut gap) = (FIRST_SEQ, false, false);
    for (frame, chunk) in pcm.as_chunks::<FRAME>().0.iter().enumerate() {
        let payload = encoder.encode(chunk, FRAME);
        let dtx_packet = payload.len() <= 2;
        let send = !(dtx_packet && in_dtx);
        in_dtx = dtx_packet;
        if send {
            reference.decode(&payload, &mut decoded).unwrap();
            sent.push(Sent {
                frame: frame as u64,
                seq,
                timestamp: FIRST_TS.wrapping_add((frame * FRAME) as u32),
                marker: std::mem::take(&mut gap),
                payload,
            });
            seq += 1;
        } else {
            reference.conceal(&mut decoded).unwrap();
            gap = true;
        }
        clean.extend(decoded.chunks(2).map(|pair| pair[0]));
    }
    (sent, clean)
}

/// The time a frame's packet leaves the sender, in ms: when the frame is complete.
pub fn sent_ms(frame: u64) -> f64 {
    (frame + 1) as f64 * 20.0
}

/// What a stream played from a list of (arrival ms, packet).
pub struct Played {
    pub stream: PlayoutStream,
    /// Both channels, interleaved.
    pub output: Vec<f32>,
    pub events: Vec<pylon_voice_playout::FrameEvent>,
    /// The stream's stats after each pull, with the pull's time in ms.
    pub timeline: Vec<(f64, PlayoutStats)>,
}

impl Played {
    pub fn left(&self) -> Vec<f32> {
        self.output.chunks(2).map(|pair| pair[0]).collect()
    }

    /// The output samples (left) of an event.
    pub fn frame_of(&self, event: &pylon_voice_playout::FrameEvent) -> Vec<f32> {
        let start = event.position as usize;
        (start..start + event.samples as usize)
            .map(|i| self.output.get(i * 2).copied().unwrap_or(0.0))
            .collect()
    }
}

/// Plays packets arriving at the given times (ms from the start) through a stream pulled
/// `pull_frames` at a time for `seconds`.
pub fn play(
    arrivals: &[(f64, Sent)],
    seconds: f64,
    pull_frames: usize,
    config: PlayoutConfig,
) -> Played {
    play_with_gap(arrivals, seconds, pull_frames, config, None)
}

/// As `play`, but nothing is pulled from `gap.0` ms for `gap.1` ms (the receiver stalled): the
/// pulls after it come that much later, `seconds` counting only the time pulled.
pub fn play_with_gap(
    arrivals: &[(f64, Sent)],
    seconds: f64,
    pull_frames: usize,
    config: PlayoutConfig,
    gap: Option<(f64, f64)>,
) -> Played {
    let pulls = Pulls {
        gap,
        ..Pulls::default()
    };
    play_pulled(arrivals, seconds, pull_frames, config, pulls)
}

/// How the simulated device pulls.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pulls {
    /// Nothing is pulled from `.0` ms for `.1` ms: a receiver that stalled, or an output that
    /// went away and came back.
    pub gap: Option<(f64, f64)>,
    /// What arrived during the gap is dropped (an output away, its feeder dropping the packets)
    /// rather than inserted at the first pull after it (a stalled receiver reading its backlog).
    pub drop_in_gap: bool,
    /// The output's latency: each pull's first sample plays this long after the pull, which is
    /// what the arrival times are compared with.
    pub lead_ms: f64,
}

/// As `play`, pulled as `pulls` says. The times in `timeline` are the pulls' (on the arrival
/// clock), not their play times.
pub fn play_pulled(
    arrivals: &[(f64, Sent)],
    seconds: f64,
    pull_frames: usize,
    config: PlayoutConfig,
    pulls: Pulls,
) -> Played {
    let mut order: Vec<&(f64, Sent)> = arrivals.iter().collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut stream = PlayoutStream::new(config).unwrap();
    let start = Instant::now();
    let lead_ns = (pulls.lead_ms * 1e6) as u64;
    let mut out = vec![0f32; pull_frames * 2];
    let mut output = Vec::new();
    let mut events = Vec::new();
    let mut timeline = Vec::new();
    let mut next = 0;
    let mut pulled = 0u64;
    let mut skipped_ns = 0u64;
    while (pulled as f64) < seconds * RATE as f64 {
        let mut now_ns = pulled * 1_000_000_000 / RATE as u64 + skipped_ns;
        if let Some((at, length)) = pulls.gap
            && skipped_ns == 0
            && now_ns as f64 / 1e6 >= at
        {
            skipped_ns = (length * 1e6) as u64;
            now_ns += skipped_ns;
            if pulls.drop_in_gap {
                while order
                    .get(next)
                    .is_some_and(|(arrival, _)| *arrival <= now_ns as f64 / 1e6)
                {
                    next += 1;
                }
            }
        }
        let now_ms = now_ns as f64 / 1e6;
        while let Some((arrival, packet)) = order.get(next) {
            if *arrival > now_ms {
                break;
            }
            stream.insert(
                packet.packet(),
                start + Duration::from_nanos((arrival * 1e6) as u64),
            );
            next += 1;
        }
        let now = start + Duration::from_nanos(now_ns);
        stream.pull(&mut out, now + Duration::from_nanos(lead_ns), now);
        output.extend_from_slice(&out);
        while let Some(event) = stream.next_event() {
            events.push(event);
        }
        timeline.push((now_ms, stream.stats()));
        pulled += pull_frames as u64;
    }
    Played {
        stream,
        output,
        events,
        timeline,
    }
}

/// Every packet `base_ms` after it was sent, but what arrives from `at_ms` for `stall_ms` is
/// read only at its end (a network that held it, or, with the pulls stopped too, a receiver that
/// stalled, whose network thread stamps the backlog as it wakes): in order, its stamps spread
/// evenly over the `spread_ms` after the end.
pub fn held_back(
    sent: &[Sent],
    base_ms: f64,
    at_ms: f64,
    stall_ms: f64,
    spread_ms: f64,
) -> Vec<(f64, Sent)> {
    let end = at_ms + stall_ms;
    let held = sent
        .iter()
        .filter(|p| (at_ms..end).contains(&(sent_ms(p.frame) + base_ms)))
        .count()
        .max(1);
    let mut k = 0;
    sent.iter()
        .map(|p| {
            let t = sent_ms(p.frame) + base_ms;
            let t = if (at_ms..end).contains(&t) {
                k += 1;
                end + spread_ms * k as f64 / held as f64
            } else {
                t
            };
            (t, p.clone())
        })
        .collect()
}

/// Every packet arriving `base_ms` after it was sent.
pub fn on_time(sent: &[Sent], base_ms: f64) -> Vec<(f64, Sent)> {
    sent.iter()
        .map(|p| (sent_ms(p.frame) + base_ms, p.clone()))
        .collect()
}

/// A steady sine at `hz`, -20 dBFS RMS, for `seconds`.
pub fn steady_tone(hz: f64, seconds: f64) -> Vec<f32> {
    source_pcm(Source::Tone { hz }, seconds, 0)
}

/// `seconds` of `Music`.
pub fn music(seconds: f64, seed: u64) -> Vec<f32> {
    source_pcm(Source::Music, seconds, seed)
}

/// `seconds` of a source that needs no clips.
pub fn source_pcm(source: Source, seconds: f64, seed: u64) -> Vec<f32> {
    let mut talker = Talker::with_source(source, Vec::new(), seed);
    let mut pcm = vec![0f32; (seconds * RATE as f64) as usize];
    talker.frame(&mut pcm);
    pcm
}

/// Music-like sound that never pauses: a three-note chord of a pentatonic scale every 400 ms
/// (each note a few harmonics, detuned by up to 5 cents, with 5.5 Hz vibrato and an attack and
/// decay), a bass note every 800 ms, and a noise hi-hat every 200 ms. Its voices are not in
/// whole-number ratios, so it has no short period that repeats cleanly.
pub struct Music {
    rng: Rng,
    n: u64,
    /// (frequency, phase, age in samples, harmonics, gain) per voice: three chord notes, a bass.
    voices: [(f64, f64, u64, usize, f64); 4],
    hat: f64,
}

/// A minor pentatonic, in semitones above A.
const PENTATONIC: [i32; 5] = [0, 3, 5, 7, 10];

impl Music {
    pub fn new(seed: u64) -> Self {
        Music {
            rng: Rng::new(seed ^ 0x3C6E_F372),
            n: 0,
            voices: [(0.0, 0.0, 0, 1, 0.0); 4],
            hat: 0.0,
        }
    }

    fn note(&mut self, low_octave: i32, octaves: i32) -> f64 {
        let degree = (self.rng.next_u64() % (5 * octaves as u64)) as i32;
        let semitone = 12 * (low_octave + degree / 5) + PENTATONIC[(degree % 5) as usize];
        let cents = self.rng.range(-5.0, 5.0);
        // A1 is 55 Hz.
        55.0 * 2f64.powf((semitone as f64 + cents / 100.0) / 12.0)
    }

    pub fn next(&mut self) -> f32 {
        let chord = (RATE as u64) * 2 / 5;
        if self.n.is_multiple_of(chord) {
            for voice in 0..3 {
                let freq = self.note(2, 2);
                self.voices[voice] = (freq, self.voices[voice].1, 0, 5, 0.07);
            }
        }
        if self.n.is_multiple_of(2 * chord) {
            let freq = self.note(0, 1);
            self.voices[3] = (freq, self.voices[3].1, 0, 4, 0.11);
        }
        if self.n.is_multiple_of(chord / 2) {
            self.hat = 1.0;
        }
        let t = self.n as f64 / RATE as f64;
        let vibrato = 1.0 + 0.0025 * (std::f64::consts::TAU * 5.5 * t).sin();
        let mut out = 0.0;
        for (freq, phase, age, harmonics, gain) in self.voices.iter_mut() {
            let attack = (*age as f64 / (0.01 * RATE as f64)).min(1.0);
            let decay = 0.5 + 0.5 * (-(*age as f64) / (0.2 * RATE as f64)).exp();
            let tone: f64 = (1..=*harmonics)
                .map(|h| (*phase * h as f64).sin() / (h as f64).powf(1.5))
                .sum();
            out += tone * attack * decay * *gain;
            *phase = (*phase + std::f64::consts::TAU * *freq * vibrato / RATE as f64)
                % (std::f64::consts::TAU * 1000.0);
            *age += 1;
        }
        out += self.hat * 0.04 * (self.rng.uniform() * 2.0 - 1.0);
        self.hat *= (-1.0 / (0.015 * RATE as f64)).exp();
        self.n += 1;
        out as f32
    }
}

/// A clip without its leading and trailing silence: from the first 10 ms louder than -45 dBFS to
/// the end of the last.
pub fn trim_silence(clip: Vec<f32>) -> Vec<f32> {
    let step = RATE / 100;
    let loud = |i: &usize| rms_dbfs(&clip[i * step..(i + 1) * step]) > -45.0;
    let blocks = clip.len() / step;
    let first = (0..blocks).find(loud).unwrap_or(0);
    let last = (0..blocks).rev().find(loud).map_or(blocks, |b| b + 1);
    clip[first * step..last * step].to_vec()
}
