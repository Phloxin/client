// The voice part of the control protocol (PROTOCOL.md, "Voice" to the end): the requests' names
// and fields as the host writes them, read and checked here into what `voice` acts on, and the
// messages the sidecar writes. Built with or without the `voice` feature: a sidecar without it
// still knows the names, to refuse them as the document says, and one without `video` the names of
// pictures.
//
// Like every message, a refusal never repeats what the host sent: a field is named, its value
// never is (a request may carry a key).

#![cfg_attr(not(all(feature = "video", any(target_os = "linux", target_os = "windows"))), allow(dead_code))]

use pylon_media::{DecryptDrops, IceState, MicStats};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::{self, Binding};

/// Every voice request's name. `start` and `key` are the share's names with a voice meaning.
pub const REQUESTS: [&str; 19] = [
    "open_voice",
    "open_voice_preview",
    "devices",
    "set_devices",
    "set_mic",
    "set_monitor",
    "set_muted",
    "set_profile",
    "add_sink",
    "add_video_sink",
    "remove_sink",
    "set_stream",
    "set_sink_audio",
    "set_stream_bus",
    "set_output",
    "recv_key",
    "recv_key_remove",
    "restart_ice",
    "test_fail_video",
];

/// The share's requests a voice process refuses.
pub const SHARE_ONLY: [&str; 7] = ["capture", "open", "set_max_bitrate", "set_codec", "preview", "test_drop_media", "test_end_audio"];

/// The microphone profiles, noise suppressions and echo references this sidecar takes
/// (`hello.voice`).
pub const OPUS: [&str; 2] = ["speech", "hifi"];
pub const NOISE_SUPPRESSION: [&str; 3] = ["off", "rnnoise", "standard"];
pub const ECHO_REFERENCE: [&str; 2] = ["own", "loopback"];

/// `hello.voice`.
#[derive(Debug, Serialize)]
pub struct VoiceHello {
    pub opus: [&'static str; 2],
    pub noise_suppression: [&'static str; 3],
    pub echo_reference: [&'static str; 2],
}

pub const HELLO: VoiceHello = VoiceHello { opus: OPUS, noise_suppression: NOISE_SUPPRESSION, echo_reference: ECHO_REFERENCE };

/// `hello.video`: what this sidecar decodes here, and whether it hands pictures out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VideoHello {
    pub decode: Vec<CodecDecode>,
    pub surfaces: bool,
}

/// One codec of `hello.video.decode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CodecDecode {
    pub codec: &'static str,
    pub hardware: bool,
    pub software: bool,
}

impl VideoHello {
    /// What is said when the GPU's questions did not come back in time: no hardware decoder, no
    /// surfaces, H264 alone (in software, which needs no GPU to be known).
    pub fn unanswered() -> VideoHello {
        VideoHello { decode: vec![CodecDecode { codec: "H264", hardware: false, software: true }], surfaces: false }
    }

    /// The codec `name`'s entry, when it is listed.
    pub fn codec(&self, name: &str) -> Option<CodecDecode> {
        self.decode.iter().find(|entry| entry.codec == name).copied()
    }
}

// ─── Requests ────────────────────────────────────────────────────

/// A microphone profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opus {
    Speech,
    Hifi,
}

impl Opus {
    pub fn name(self) -> &'static str {
        match self {
            Opus::Speech => "speech",
            Opus::Hifi => "hifi",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoReference {
    Own,
    Loopback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoiseSuppression {
    Off,
    Rnnoise,
    Standard,
}

/// `settings`, every field said.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChainSettings {
    pub echo_cancellation: bool,
    pub echo_reference: EchoReference,
    pub noise_suppression: NoiseSuppression,
    pub gain_control: bool,
    pub gate: bool,
    pub gate_threshold: f32,
}

/// `set_mic`: the fields said.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SettingsChange {
    pub echo_cancellation: Option<bool>,
    pub echo_reference: Option<EchoReference>,
    pub noise_suppression: Option<NoiseSuppression>,
    pub gain_control: Option<bool>,
    pub gate: Option<bool>,
    pub gate_threshold: Option<f32>,
}

/// Our own sending key, as `send.e2ee` and `set_profile.e2ee` give it, checked as the
/// microphone's. Never printed with its key.
#[derive(Clone, PartialEq)]
pub struct MicE2ee(pub pylon_media::E2eeParams);

impl std::fmt::Debug for MicE2ee {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MicE2ee").field("format", &self.0.format).field("epoch", &self.0.epoch).field("kid", &self.0.kid).finish_non_exhaustive()
    }
}

/// `open_voice`.
#[derive(Debug)]
pub struct OpenVoice {
    pub router_rtp_capabilities: Value,
    pub send_transport: Value,
    /// `None`: `null`, in the clear.
    pub e2ee: Option<MicE2ee>,
    pub opus: Opus,
    pub receive_transport: Value,
    pub input: String,
    pub output: String,
    pub settings: ChainSettings,
    pub volume: f32,
    pub muted: bool,
    pub deafened: bool,
    /// The call receives pictures here (`add_video_sink`).
    pub video: bool,
}

/// `open_voice_preview`.
#[derive(Debug)]
pub struct OpenPreview {
    pub input: String,
    pub output: String,
    pub settings: ChainSettings,
    pub opus: Opus,
    pub monitor: bool,
}

/// `set_profile`.
#[derive(Debug)]
pub struct SetProfile {
    pub opus: Opus,
    pub transport: Value,
    pub e2ee: Option<MicE2ee>,
}

/// What an audio sink plays: the source's kind at the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioKind {
    Microphone,
    StreamAudio,
}

impl AudioKind {
    pub fn name(self) -> &'static str {
        match self {
            AudioKind::Microphone => "microphone",
            AudioKind::StreamAudio => "stream_audio",
        }
    }
}

/// What a video sink shows: the source's kind at the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoKind {
    Webcam,
    Stream,
}

impl VideoKind {
    pub fn name(self) -> &'static str {
        match self {
            VideoKind::Webcam => "webcam",
            VideoKind::Stream => "stream",
        }
    }
}

/// `add_sink`.
#[derive(Debug)]
pub struct AddSink {
    pub sink: u32,
    pub client: u64,
    pub kind: AudioKind,
    /// With `StreamAudio` only.
    pub stream_key: Option<String>,
    pub rtp_parameters: Value,
    pub gain: f32,
    pub muted: bool,
}

/// `add_video_sink`.
#[derive(Debug)]
pub struct AddVideoSink {
    pub sink: u32,
    pub client: u64,
    pub kind: VideoKind,
    /// With `Stream` only.
    pub stream_key: Option<String>,
    pub rtp_parameters: Value,
}

/// `set_sink_audio`: the fields said.
#[derive(Debug, PartialEq)]
pub struct SetSinkAudio {
    pub sink: u64,
    pub gain: Option<f32>,
    pub muted: Option<bool>,
}

/// `set_stream_bus`.
#[derive(Debug, PartialEq)]
pub struct SetStreamBus {
    pub gain: f32,
    pub ramp_ms: f64,
}

/// What `test_fail_video` makes fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailPart {
    /// The sink's hardware decoder: software takes over.
    Hardware,
    /// The sink: `video_sink_failed`.
    Sink,
}

/// `test_fail_video`.
#[derive(Debug, PartialEq)]
pub struct TestFailVideo {
    pub sink: u64,
    pub part: FailPart,
}

/// `set_stream`.
#[derive(Debug, PartialEq)]
pub struct SetStream {
    pub client: u64,
    pub gain: Option<f32>,
    pub muted: Option<bool>,
}

/// `set_output`.
#[derive(Debug, PartialEq)]
pub struct SetOutput {
    pub volume: Option<f32>,
    pub deafened: Option<bool>,
}

/// `recv_key`. Never printed with its key.
#[derive(PartialEq)]
pub struct RecvKey {
    pub sender: u64,
    pub format: u8,
    pub epoch: u8,
    pub key: [u8; pylon_media::KEY_LEN],
}

impl std::fmt::Debug for RecvKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecvKey").field("sender", &self.sender).field("format", &self.format).field("epoch", &self.epoch).finish_non_exhaustive()
    }
}

/// `recv_key_remove`.
#[derive(Debug, PartialEq)]
pub struct RecvKeyRemove {
    pub sender: Option<u64>,
    pub epoch: Option<u8>,
}

/// Which of a call's two transports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Send,
    Receive,
}

/// `restart_ice`.
#[derive(Debug)]
pub struct RestartIce {
    pub transport: Transport,
    pub ice_parameters: Value,
}

/// `set_devices`: `"default"` or a device id per side named.
#[derive(Debug, PartialEq)]
pub struct SetDevices {
    pub input: Option<String>,
    pub output: Option<String>,
}

// The fields as they come. Numbers are read as numbers and checked here, so a value out of its
// range is said as such.

#[derive(Deserialize)]
struct SettingsFields {
    echo_cancellation: bool,
    echo_reference: String,
    noise_suppression: String,
    gain_control: bool,
    gate: bool,
    gate_threshold: f64,
}

#[derive(Deserialize)]
struct SettingsChangeFields {
    #[serde(default)]
    echo_cancellation: Option<bool>,
    #[serde(default)]
    echo_reference: Option<String>,
    #[serde(default)]
    noise_suppression: Option<String>,
    #[serde(default)]
    gain_control: Option<bool>,
    #[serde(default)]
    gate: Option<bool>,
    #[serde(default)]
    gate_threshold: Option<f64>,
}

#[derive(Deserialize)]
struct DeviceField {
    device: String,
}

#[derive(Deserialize)]
struct TransportField {
    transport: Value,
}

#[derive(Deserialize)]
struct SendFields {
    transport: Value,
    #[serde(deserialize_with = "Option::deserialize")]
    e2ee: Option<E2eeFields>,
    opus: String,
}

#[derive(Deserialize)]
struct E2eeFields {
    format: u64,
    epoch: u64,
    key: String,
    kid: u64,
    counter: u64,
    source: Binding,
}

#[derive(Deserialize)]
struct OpenVoiceFields {
    router_rtp_capabilities: Value,
    send: SendFields,
    receive: TransportField,
    input: DeviceField,
    output: DeviceField,
    settings: SettingsFields,
    #[serde(default)]
    volume: Option<f64>,
    muted: bool,
    deafened: bool,
    video: bool,
}

#[derive(Deserialize)]
struct OpenPreviewFields {
    input: DeviceField,
    #[serde(default)]
    output: Option<DeviceField>,
    settings: SettingsFields,
    #[serde(default)]
    opus: Option<String>,
    #[serde(default)]
    monitor: Option<bool>,
}

#[derive(Deserialize)]
struct SetProfileFields {
    opus: String,
    transport: Value,
    #[serde(deserialize_with = "Option::deserialize")]
    e2ee: Option<E2eeFields>,
}

#[derive(Deserialize)]
struct AddSinkFields {
    sink: u64,
    client: String,
    kind: String,
    #[serde(default)]
    stream_key: Option<String>,
    rtp_parameters: Value,
    #[serde(default)]
    gain: Option<f64>,
    #[serde(default)]
    muted: Option<bool>,
}

#[derive(Deserialize)]
struct AddVideoSinkFields {
    sink: u64,
    client: String,
    kind: String,
    #[serde(default)]
    stream_key: Option<String>,
    rtp_parameters: Value,
}

#[derive(Deserialize)]
struct SinkField {
    sink: u64,
}

#[derive(Deserialize)]
struct SetSinkAudioFields {
    sink: u64,
    #[serde(default)]
    gain: Option<f64>,
    #[serde(default)]
    muted: Option<bool>,
}

#[derive(Deserialize)]
struct SetStreamBusFields {
    gain: f64,
    ramp_ms: f64,
}

#[derive(Deserialize)]
struct TestFailVideoFields {
    sink: u64,
    part: String,
}

#[derive(Deserialize)]
struct SetStreamFields {
    client: String,
    #[serde(default)]
    gain: Option<f64>,
    #[serde(default)]
    muted: Option<bool>,
}

#[derive(Deserialize)]
struct SetOutputFields {
    #[serde(default)]
    volume: Option<f64>,
    #[serde(default)]
    deafened: Option<bool>,
}

#[derive(Deserialize)]
struct RecvKeyFields {
    sender: String,
    format: u64,
    epoch: u64,
    key: String,
}

#[derive(Deserialize)]
struct RecvKeyRemoveFields {
    #[serde(default)]
    sender: Option<String>,
    #[serde(default)]
    epoch: Option<u64>,
}

#[derive(Deserialize)]
struct RestartIceFields {
    transport: String,
    ice_parameters: Value,
}

#[derive(Deserialize)]
struct SetDevicesFields {
    #[serde(default)]
    input: Option<DeviceField>,
    #[serde(default)]
    output: Option<DeviceField>,
}

#[derive(Deserialize)]
struct OnField {
    on: bool,
}

#[derive(Deserialize)]
struct MutedField {
    muted: bool,
}

/// The fields of a request, or why they do not fit, without their values.
fn fields<T: for<'de> Deserialize<'de>>(body: Value) -> Result<T, String> {
    serde_json::from_value(body).map_err(|e| protocol::field_error(&e.to_string()))
}

fn opus(name: &str) -> Result<Opus, String> {
    match name {
        "speech" => Ok(Opus::Speech),
        "hifi" => Ok(Opus::Hifi),
        _ => Err("opus is not a profile hello.voice lists".into()),
    }
}

fn echo_reference(name: &str) -> Result<EchoReference, String> {
    match name {
        "own" => Ok(EchoReference::Own),
        "loopback" => Ok(EchoReference::Loopback),
        _ => Err("echo_reference is not one hello.voice lists".into()),
    }
}

fn noise_suppression(name: &str) -> Result<NoiseSuppression, String> {
    match name {
        "off" => Ok(NoiseSuppression::Off),
        "rnnoise" => Ok(NoiseSuppression::Rnnoise),
        "standard" => Ok(NoiseSuppression::Standard),
        _ => Err("noise_suppression is not one hello.voice lists".into()),
    }
}

fn threshold(value: f64) -> Result<f32, String> {
    if (0.0..=100.0).contains(&value) { Ok(value as f32) } else { Err("gate_threshold is not in 0 to 100".into()) }
}

/// A gain or volume: 0 to 2.
fn gain(name: &str, value: f64) -> Result<f32, String> {
    if (0.0..=2.0).contains(&value) { Ok(value as f32) } else { Err(format!("{name} is not in 0 to 2")) }
}

fn device(field: DeviceField, name: &str) -> Result<String, String> {
    if field.device.is_empty() {
        return Err(format!("{name}.device is neither \"default\" nor a device id"));
    }
    Ok(field.device)
}

/// A client id: a snowflake as a decimal string of at most 20 digits.
pub fn client_id(text: &str, name: &str) -> Result<u64, String> {
    let not = || format!("{name} is not a client id");
    if text.is_empty() || text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(not());
    }
    text.parse().map_err(|_| not())
}

fn epoch(value: u64) -> Result<u8, String> {
    u8::try_from(value).map_err(|_| "epoch is not in 0 to 255".to_string())
}

fn settings(fields: SettingsFields) -> Result<ChainSettings, String> {
    Ok(ChainSettings {
        echo_cancellation: fields.echo_cancellation,
        echo_reference: echo_reference(&fields.echo_reference).map_err(|e| format!("settings: {e}"))?,
        noise_suppression: noise_suppression(&fields.noise_suppression).map_err(|e| format!("settings: {e}"))?,
        gain_control: fields.gain_control,
        gate: fields.gate,
        gate_threshold: threshold(fields.gate_threshold).map_err(|e| format!("settings: {e}"))?,
    })
}

/// The microphone's sending key: bound as the microphone, a kid of the host's engines.
fn mic_e2ee(fields: E2eeFields) -> Result<MicE2ee, String> {
    let format = u8::try_from(fields.format).map_err(|_| "e2ee: the format is unknown".to_string())?;
    let epoch = epoch(fields.epoch).map_err(|e| format!("e2ee: {e}"))?;
    let kid = u8::try_from(fields.kid).ok().filter(|kid| *kid != 0).ok_or_else(|| "e2ee: kid is not in 1 to 255".to_string())?;
    let counter = u32::try_from(fields.counter).map_err(|_| "e2ee: counter is not in 0 to 2^32 - 1".to_string())?;
    if fields.source.tag != 1 || fields.source.stream_key.is_some() {
        return Err("e2ee: the microphone is bound as source tag 1 with no stream key".into());
    }
    let key = protocol::decode_key(&fields.key).map_err(|e| format!("e2ee: {e}"))?;
    Ok(MicE2ee(pylon_media::E2eeParams {
        format,
        epoch,
        key,
        kid,
        counter,
        source: pylon_media::SourceBinding { tag: 1, stream_key: None },
    }))
}

/// `open_voice`'s fields, or why they do not fit (fatal).
pub fn open_voice(body: Value) -> Result<OpenVoice, String> {
    let f: OpenVoiceFields = fields(body)?;
    Ok(OpenVoice {
        router_rtp_capabilities: f.router_rtp_capabilities,
        send_transport: f.send.transport,
        e2ee: f.send.e2ee.map(mic_e2ee).transpose()?,
        opus: opus(&f.send.opus)?,
        receive_transport: f.receive.transport,
        input: device(f.input, "input")?,
        output: device(f.output, "output")?,
        settings: settings(f.settings)?,
        volume: f.volume.map(|v| gain("volume", v)).transpose()?.unwrap_or(1.0),
        muted: f.muted,
        deafened: f.deafened,
        video: f.video,
    })
}

/// `open_voice_preview`'s fields.
pub fn open_preview(body: Value) -> Result<OpenPreview, String> {
    let f: OpenPreviewFields = fields(body)?;
    Ok(OpenPreview {
        input: device(f.input, "input")?,
        output: f.output.map(|o| device(o, "output")).transpose()?.unwrap_or_else(|| "default".into()),
        settings: settings(f.settings)?,
        opus: f.opus.as_deref().map(opus).transpose()?.unwrap_or(Opus::Speech),
        monitor: f.monitor.unwrap_or(false),
    })
}

pub fn set_mic(body: Value) -> Result<SettingsChange, String> {
    let f: SettingsChangeFields = fields(body)?;
    Ok(SettingsChange {
        echo_cancellation: f.echo_cancellation,
        echo_reference: f.echo_reference.as_deref().map(echo_reference).transpose()?,
        noise_suppression: f.noise_suppression.as_deref().map(noise_suppression).transpose()?,
        gain_control: f.gain_control,
        gate: f.gate,
        gate_threshold: f.gate_threshold.map(threshold).transpose()?,
    })
}

pub fn set_profile(body: Value) -> Result<SetProfile, String> {
    let f: SetProfileFields = fields(body)?;
    Ok(SetProfile { opus: opus(&f.opus)?, transport: f.transport, e2ee: f.e2ee.map(mic_e2ee).transpose()? })
}

/// A sink's number as `add_sink` and `add_video_sink` take it.
fn sink_number(sink: u64) -> Result<u32, String> {
    u32::try_from(sink).ok().filter(|sink| *sink != 0).ok_or_else(|| "sink is not in 1 to 2^32 - 1".to_string())
}

/// The stream key a sink of `kind` has: required with the kind that names a stream (`keyed`),
/// absent or `null` with the other.
fn stream_key(keyed: bool, stream_key: Option<String>, kind: &str) -> Result<Option<String>, String> {
    match (keyed, stream_key) {
        (true, Some(key)) if !key.is_empty() => Ok(Some(key)),
        (true, _) => Err(format!("stream_key is required with kind {kind}")),
        (false, None) => Ok(None),
        (false, Some(_)) => Err(format!("stream_key is not for kind {kind}")),
    }
}

pub fn add_sink(body: Value) -> Result<AddSink, String> {
    let f: AddSinkFields = fields(body)?;
    let sink = sink_number(f.sink)?;
    let kind = match f.kind.as_str() {
        "microphone" => AudioKind::Microphone,
        "stream_audio" => AudioKind::StreamAudio,
        _ => return Err("kind is neither microphone nor stream_audio".into()),
    };
    Ok(AddSink {
        sink,
        client: client_id(&f.client, "client")?,
        stream_key: stream_key(kind == AudioKind::StreamAudio, f.stream_key, kind.name())?,
        kind,
        rtp_parameters: f.rtp_parameters,
        gain: f.gain.map(|g| gain("gain", g)).transpose()?.unwrap_or(1.0),
        muted: f.muted.unwrap_or(false),
    })
}

pub fn add_video_sink(body: Value) -> Result<AddVideoSink, String> {
    let f: AddVideoSinkFields = fields(body)?;
    let sink = sink_number(f.sink)?;
    let kind = match f.kind.as_str() {
        "webcam" => VideoKind::Webcam,
        "stream" => VideoKind::Stream,
        _ => return Err("kind is neither webcam nor stream".into()),
    };
    Ok(AddVideoSink {
        sink,
        client: client_id(&f.client, "client")?,
        stream_key: stream_key(kind == VideoKind::Stream, f.stream_key, kind.name())?,
        kind,
        rtp_parameters: f.rtp_parameters,
    })
}

/// The sink of a `remove_sink`; any number a sink of `add_sink` could not have is not added.
pub fn remove_sink(body: Value) -> Result<u64, String> {
    fields::<SinkField>(body).map(|f| f.sink)
}

/// `set_sink_audio`; a sink number no sink could have is not added.
pub fn set_sink_audio(body: Value) -> Result<SetSinkAudio, String> {
    let f: SetSinkAudioFields = fields(body)?;
    Ok(SetSinkAudio { sink: f.sink, gain: f.gain.map(|g| gain("gain", g)).transpose()?, muted: f.muted })
}

pub fn set_stream_bus(body: Value) -> Result<SetStreamBus, String> {
    let f: SetStreamBusFields = fields(body)?;
    if !(0.0..=1.0).contains(&f.gain) {
        return Err("gain is not in 0 to 1".into());
    }
    if !(0.0..=10_000.0).contains(&f.ramp_ms) {
        return Err("ramp_ms is not in 0 to 10000".into());
    }
    Ok(SetStreamBus { gain: f.gain as f32, ramp_ms: f.ramp_ms })
}

pub fn test_fail_video(body: Value) -> Result<TestFailVideo, String> {
    let f: TestFailVideoFields = fields(body)?;
    let part = match f.part.as_str() {
        "hardware" => FailPart::Hardware,
        "sink" => FailPart::Sink,
        _ => return Err("part is neither hardware nor sink".into()),
    };
    Ok(TestFailVideo { sink: f.sink, part })
}

pub fn set_stream(body: Value) -> Result<SetStream, String> {
    let f: SetStreamFields = fields(body)?;
    Ok(SetStream { client: client_id(&f.client, "client")?, gain: f.gain.map(|g| gain("gain", g)).transpose()?, muted: f.muted })
}

pub fn set_output(body: Value) -> Result<SetOutput, String> {
    let f: SetOutputFields = fields(body)?;
    Ok(SetOutput { volume: f.volume.map(|v| gain("volume", v)).transpose()?, deafened: f.deafened })
}

pub fn recv_key(body: Value) -> Result<RecvKey, String> {
    let f: RecvKeyFields = fields(body)?;
    let sender = client_id(&f.sender, "sender")?;
    let format = u8::try_from(f.format).map_err(|_| "the format is unknown".to_string())?;
    let epoch = epoch(f.epoch)?;
    let key = protocol::decode_key(&f.key)?;
    Ok(RecvKey { sender, format, epoch, key })
}

pub fn recv_key_remove(body: Value) -> Result<RecvKeyRemove, String> {
    let f: RecvKeyRemoveFields = fields(body)?;
    Ok(RecvKeyRemove { sender: f.sender.as_deref().map(|s| client_id(s, "sender")).transpose()?, epoch: f.epoch.map(epoch).transpose()? })
}

pub fn restart_ice(body: Value) -> Result<RestartIce, String> {
    let f: RestartIceFields = fields(body)?;
    let transport = match f.transport.as_str() {
        "send" => Transport::Send,
        "receive" => Transport::Receive,
        _ => return Err("transport is neither send nor receive".into()),
    };
    Ok(RestartIce { transport, ice_parameters: f.ice_parameters })
}

pub fn set_devices(body: Value) -> Result<SetDevices, String> {
    let f: SetDevicesFields = fields(body)?;
    Ok(SetDevices { input: f.input.map(|d| device(d, "input")).transpose()?, output: f.output.map(|d| device(d, "output")).transpose()? })
}

pub fn set_monitor(body: Value) -> Result<bool, String> {
    fields::<OnField>(body).map(|f| f.on)
}

pub fn set_muted(body: Value) -> Result<bool, String> {
    fields::<MutedField>(body).map(|f| f.muted)
}

// ─── Messages ────────────────────────────────────────────────────

/// A device as `devices` names it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DeviceName {
    pub id: String,
    pub name: String,
}

/// One device of the lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceOut {
    pub id: String,
    pub name: String,
    pub default: bool,
}

#[derive(Debug, Serialize)]
pub struct SendOpened {
    pub dtls_parameters: Value,
    pub rtp_parameters: Value,
}

#[derive(Debug, Serialize)]
pub struct ReceiveOpened {
    pub dtls_parameters: Value,
}

#[derive(Debug, Serialize)]
pub struct CaptureStats {
    pub overruns: u64,
    pub reopens: u64,
}

#[derive(Debug, Serialize)]
pub struct ChainStats {
    pub erle_db: Option<f32>,
    pub drift_ppm: Option<f32>,
}

/// The sending session's counters, with what is said beside them.
#[derive(Debug, Serialize)]
pub struct MicOut {
    pub opus: &'static str,
    pub muted: bool,
    #[serde(flatten)]
    pub session: MicStats,
}

#[derive(Debug, Serialize)]
pub struct ReceiveOut {
    pub ms_since_open: u64,
    pub dtls_version: Option<String>,
    pub sinks: Vec<SinkOut>,
    pub video_sinks: Vec<VideoSinkOut>,
}

/// One sink's counters: the receiving session's, then its playout's.
#[derive(Debug, Serialize)]
pub struct SinkOut {
    pub sink: u32,
    pub client: String,
    pub kind: &'static str,
    pub stream_key: Option<String>,
    pub packets: u64,
    pub bytes: u64,
    pub loss_fraction: Option<f32>,
    pub nacks: u64,
    pub decrypt_drops: DecryptDrops,
    pub lost: u64,
    pub fec_recovered: u64,
    pub concealed_ms: f64,
    pub delay_ms: f32,
    pub target_delay_ms: f32,
    pub jitter_ms: f32,
    pub underruns: u64,
    /// A stream's sound in a sync group with capture times: how much of the target is the hold.
    pub sync_hold_ms: Option<f32>,
}

impl SinkOut {
    /// A sink's row before anything is counted for it.
    pub fn new(sink: u32, client: u64, kind: AudioKind, stream_key: Option<String>) -> SinkOut {
        SinkOut {
            sink,
            client: client.to_string(),
            kind: kind.name(),
            stream_key,
            packets: 0,
            bytes: 0,
            loss_fraction: None,
            nacks: 0,
            decrypt_drops: DecryptDrops::default(),
            lost: 0,
            fec_recovered: 0,
            concealed_ms: 0.0,
            delay_ms: 0.0,
            target_delay_ms: 0.0,
            jitter_ms: 0.0,
            underruns: 0,
            sync_hold_ms: None,
        }
    }
}

/// Pictures that were not handed out, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FramesDropped {
    pub incomplete: u64,
    pub behind: u64,
    pub decode: u64,
    pub late: u64,
    pub no_surface: u64,
}

/// One video sink's row of `stats`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VideoSinkOut {
    pub sink: u32,
    pub client: String,
    pub kind: &'static str,
    pub stream_key: Option<String>,
    pub codec: &'static str,
    pub decoder: Option<String>,
    pub hardware: Option<bool>,
    /// `false`, or the reason of the sink's `video_sink_failed`.
    pub failed: Failed,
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
    pub surfaces_held: u32,
}

/// `failed` of a video sink's row: `false`, or a reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    No,
    Reason(&'static str),
}

impl Serialize for Failed {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Failed::No => serializer.serialize_bool(false),
            Failed::Reason(reason) => serializer.serialize_str(reason),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SpeakerOut {
    pub lead_ms: Option<f64>,
    pub underruns: u64,
}

/// `stats` in a voice process.
#[derive(Debug, Serialize)]
pub struct VoiceStats {
    pub ms_since_open: u64,
    pub capture: CaptureStats,
    pub chain: ChainStats,
    pub mic: Option<MicOut>,
    pub receive: Option<ReceiveOut>,
    pub speaker: Option<SpeakerOut>,
}

/// A message of the voice, externally tagged by its name.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Message {
    /// `hello` with `voice` beside the share's fields, from a sidecar that carries voice.
    Hello {
        protocol: u32,
        engine: &'static str,
        codecs: Vec<&'static str>,
        sources: Vec<&'static str>,
        audio_backends: Vec<&'static str>,
        voice: VoiceHello,
        /// Absent in a sidecar that hands no picture out here.
        #[serde(skip_serializing_if = "Option::is_none")]
        video: Option<VideoHello>,
    },
    VoiceOpened {
        send: SendOpened,
        receive: ReceiveOpened,
        input: Option<DeviceName>,
        output: Option<DeviceName>,
    },
    VoicePreviewOpened {
        input: Option<DeviceName>,
        output: Option<DeviceName>,
    },
    Devices {
        inputs: Vec<DeviceOut>,
        outputs: Vec<DeviceOut>,
    },
    DevicesChanged {
        inputs: Vec<DeviceOut>,
        outputs: Vec<DeviceOut>,
    },
    MicLevel {
        level: f32,
        gate_open: bool,
        gate_gain: f32,
        threshold: f32,
        input_dbfs: Option<f32>,
        output_dbfs: Option<f32>,
    },
    MicSpeaking {
        sound: bool,
        talking: bool,
    },
    MicDevice {
        state: &'static str,
        id: Option<String>,
        name: Option<String>,
    },
    SpeakerDevice {
        state: &'static str,
        id: Option<String>,
        name: Option<String>,
    },
    RemoteTalking {
        client: String,
        talking: bool,
    },
    VideoSinkOpened {
        sink: u32,
        codec: &'static str,
        decoder: String,
        hardware: bool,
    },
    VideoSinkFailed {
        sink: u32,
        reason: &'static str,
        message: String,
    },
    ProfileSet {
        opus: &'static str,
        dtls_parameters: Value,
        rtp_parameters: Value,
    },
    IceRestart {
        transport: &'static str,
        outcome: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    IceState {
        state: IceState,
        transport: &'static str,
    },
    Connected {
        transport: &'static str,
    },
    Stats(VoiceStats),
    /// `error`, with the sink it is about when it is about one.
    Error {
        message: String,
        fatal: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        sink: Option<u32>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Reply;
    use serde_json::json;

    // The examples in PROTOCOL.md, as written there, with their elisions filled in.
    fn open_voice_example() -> Value {
        json!({
          "router_rtp_capabilities": {"codecs": [], "headerExtensions": []},
          "send": {"transport": {"id": "7c0e1d22", "ice_parameters": {}, "ice_candidates": [], "dtls_parameters": {}},
                   "e2ee": {"format": 1, "epoch": 5, "key": "AAECAwQFBgcICQoLDA0ODw==", "kid": 2, "counter": 811234,
                            "source": {"tag": 1}},
                   "opus": "speech"},
          "receive": {"transport": {"id": "9f31a0b4", "ice_parameters": {}, "ice_candidates": [], "dtls_parameters": {}}},
          "input": {"device": "default"},
          "output": {"device": "default"},
          "settings": {"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "rnnoise",
                       "gain_control": false, "gate": false, "gate_threshold": 15},
          "volume": 1,
          "muted": false,
          "deafened": false,
          "video": true})
    }

    #[test]
    fn the_documents_open_voice_reads_and_each_field_that_does_not_fit_is_named_without_its_value() {
        let open = open_voice(open_voice_example()).unwrap();
        assert_eq!(open.opus, Opus::Speech);
        let e2ee = open.e2ee.unwrap().0;
        assert_eq!((e2ee.format, e2ee.epoch, e2ee.kid, e2ee.counter), (1, 5, 2, 811_234));
        assert_eq!(e2ee.key, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!((open.input.as_str(), open.output.as_str(), open.volume, open.muted, open.deafened), ("default", "default", 1.0, false, false));
        assert_eq!(open.settings.noise_suppression, NoiseSuppression::Rnnoise);
        assert_eq!(open.settings.gate_threshold, 15.0);

        let refused = |change: &dyn Fn(&mut Value)| {
            let mut body = open_voice_example();
            change(&mut body);
            open_voice(body).unwrap_err()
        };
        assert_eq!(refused(&|b| drop(b["settings"].as_object_mut().unwrap().remove("gate_threshold"))), "missing field `gate_threshold`");
        assert_eq!(refused(&|b| drop(b.as_object_mut().unwrap().remove("muted"))), "missing field `muted`");
        assert_eq!(refused(&|b| drop(b.as_object_mut().unwrap().remove("deafened"))), "missing field `deafened`");
        // `null` must be said: absent is missing.
        assert_eq!(refused(&|b| drop(b["send"].as_object_mut().unwrap().remove("e2ee"))), "missing field `e2ee`");
        let mut body = open_voice_example();
        body["send"]["e2ee"] = Value::Null;
        assert!(open_voice(body).unwrap().e2ee.is_none());
        // Absent volume is 1.
        let mut body = open_voice_example();
        body.as_object_mut().unwrap().remove("volume");
        assert_eq!(open_voice(body).unwrap().volume, 1.0);

        assert_eq!(refused(&|b| b["send"]["opus"] = json!("music")), "opus is not a profile hello.voice lists");
        assert_eq!(refused(&|b| b["settings"]["noise_suppression"] = json!("krisp")), "settings: noise_suppression is not one hello.voice lists");
        assert_eq!(refused(&|b| b["settings"]["echo_reference"] = json!("other")), "settings: echo_reference is not one hello.voice lists");
        assert_eq!(refused(&|b| b["settings"]["gate_threshold"] = json!(100.5)), "settings: gate_threshold is not in 0 to 100");
        assert_eq!(refused(&|b| b["volume"] = json!(2.01)), "volume is not in 0 to 2");
        assert_eq!(refused(&|b| b["send"]["e2ee"]["kid"] = json!(0)), "e2ee: kid is not in 1 to 255");
        assert_eq!(refused(&|b| b["send"]["e2ee"]["kid"] = json!(256)), "e2ee: kid is not in 1 to 255");
        assert_eq!(refused(&|b| b["send"]["e2ee"]["epoch"] = json!(256)), "e2ee: epoch is not in 0 to 255");
        assert_eq!(refused(&|b| b["send"]["e2ee"]["source"] = json!({"tag": 4, "stream_key": "1:2:x"})), "e2ee: the microphone is bound as source tag 1 with no stream key");
        assert_eq!(refused(&|b| b["send"]["e2ee"]["key"] = json!("AAECAwQFBgcICQoLDA0O")), "e2ee: key is 15 bytes, expected 16");
        assert_eq!(refused(&|b| b["input"]["device"] = json!("")), "input.device is neither \"default\" nor a device id");
        assert_eq!(refused(&|b| b["muted"] = json!("yes")), "the fields do not fit the message");
    }

    #[test]
    fn the_preview_takes_its_defaults() {
        let body = json!({"input": {"device": "default"},
            "settings": {"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "rnnoise",
                         "gain_control": false, "gate": true, "gate_threshold": 15}});
        let preview = open_preview(body.clone()).unwrap();
        assert_eq!((preview.output.as_str(), preview.opus, preview.monitor), ("default", Opus::Speech, false));
        let mut hifi = body;
        hifi["opus"] = json!("hifi");
        hifi["monitor"] = json!(true);
        hifi["output"] = json!({"device": "alsa_output.usb"});
        let preview = open_preview(hifi).unwrap();
        assert_eq!((preview.output.as_str(), preview.opus, preview.monitor), ("alsa_output.usb", Opus::Hifi, true));
    }

    #[test]
    fn client_ids_are_decimal_strings_up_to_2_to_the_64_minus_1() {
        assert_eq!(client_id("1204998712233918464", "client"), Ok(1_204_998_712_233_918_464));
        assert_eq!(client_id("18446744073709551615", "client"), Ok(u64::MAX));
        for bad in ["18446744073709551616", "", "-1", "12a", "1.5", "000000000000000000001"] {
            assert_eq!(client_id(bad, "sender"), Err("sender is not a client id".into()), "{bad}");
        }
    }

    #[test]
    fn the_documents_call_requests_read() {
        let sink = add_sink(json!({"sink": 41, "client": "1204998712233918464", "kind": "microphone",
            "rtp_parameters": {"mid": "3", "encodings": [{"ssrc": 30419112}]}, "gain": 1, "muted": false}))
        .unwrap();
        assert_eq!((sink.sink, sink.client, sink.kind, sink.stream_key, sink.gain, sink.muted), (41, 1_204_998_712_233_918_464, AudioKind::Microphone, None, 1.0, false));
        let defaults = add_sink(json!({"sink": 4294967295u64, "client": "1", "kind": "microphone", "rtp_parameters": {}})).unwrap();
        assert_eq!((defaults.sink, defaults.gain, defaults.muted), (u32::MAX, 1.0, false));
        assert_eq!(add_sink(json!({"sink": 0, "client": "1", "kind": "microphone", "rtp_parameters": {}})).unwrap_err(), "sink is not in 1 to 2^32 - 1");
        assert_eq!(add_sink(json!({"sink": 4294967296u64, "client": "1", "kind": "microphone", "rtp_parameters": {}})).unwrap_err(), "sink is not in 1 to 2^32 - 1");
        assert_eq!(add_sink(json!({"sink": 1, "client": "1", "kind": "microphone", "rtp_parameters": {}, "gain": 3})).unwrap_err(), "gain is not in 0 to 2");
        assert_eq!(add_sink(json!({"sink": 1, "client": 1, "kind": "microphone", "rtp_parameters": {}})).unwrap_err(), "the fields do not fit the message");

        assert_eq!(remove_sink(json!({"sink": 41})), Ok(41));
        assert_eq!(set_stream(json!({"client": "1204998712233918464", "gain": 1.5, "muted": false})), Ok(SetStream { client: 1_204_998_712_233_918_464, gain: Some(1.5), muted: Some(false) }));
        assert_eq!(set_stream(json!({"client": "7"})), Ok(SetStream { client: 7, gain: None, muted: None }));
        assert_eq!(set_output(json!({"volume": 0.8, "deafened": false})), Ok(SetOutput { volume: Some(0.8), deafened: Some(false) }));
        assert_eq!(set_output(json!({})), Ok(SetOutput { volume: None, deafened: None }));
        assert_eq!(set_output(json!({"volume": -0.1})).unwrap_err(), "volume is not in 0 to 2");

        let key = recv_key(json!({"sender": "1204998712233918464", "format": 1, "epoch": 6, "key": "AAECAwQFBgcICQoLDA0ODw=="})).unwrap();
        assert_eq!((key.sender, key.format, key.epoch), (1_204_998_712_233_918_464, 1, 6));
        assert!(!format!("{key:?}").contains("AAEC") && !format!("{key:?}").contains("key:"));
        assert_eq!(recv_key(json!({"sender": "1", "format": 1, "epoch": 256, "key": "AAECAwQFBgcICQoLDA0ODw=="})).unwrap_err(), "epoch is not in 0 to 255");
        assert_eq!(recv_key(json!({"sender": "1", "format": 1, "epoch": 1, "key": "AAECAwQFBgcICQoLDA0ODx=="})).unwrap_err(), "key is not base64");
        assert_eq!(recv_key_remove(json!({"epoch": 5})), Ok(RecvKeyRemove { sender: None, epoch: Some(5) }));
        assert_eq!(recv_key_remove(json!({"sender": "1204998712233918464"})), Ok(RecvKeyRemove { sender: Some(1_204_998_712_233_918_464), epoch: None }));
        assert_eq!(recv_key_remove(json!({})), Ok(RecvKeyRemove { sender: None, epoch: None }));

        let restart = restart_ice(json!({"transport": "receive", "ice_parameters": {"usernameFragment": "q3x", "password": "e9f", "iceLite": true}})).unwrap();
        assert_eq!(restart.transport, Transport::Receive);
        assert_eq!(restart_ice(json!({"transport": "video", "ice_parameters": {}})).unwrap_err(), "transport is neither send nor receive");

        assert_eq!(set_devices(json!({"input": {"device": "alsa_input.usb-Blue_Yeti-00.analog-stereo"}, "output": {"device": "default"}})), Ok(SetDevices { input: Some("alsa_input.usb-Blue_Yeti-00.analog-stereo".into()), output: Some("default".into()) }));
        assert_eq!(set_mic(json!({})), Ok(SettingsChange::default()));
        let change = set_mic(json!({"noise_suppression": "standard", "gate": true, "gate_threshold": 32.5})).unwrap();
        assert_eq!((change.noise_suppression, change.gate, change.gate_threshold, change.echo_cancellation), (Some(NoiseSuppression::Standard), Some(true), Some(32.5), None));
        assert_eq!(set_mic(json!({"gate_threshold": -1})).unwrap_err(), "gate_threshold is not in 0 to 100");
        assert_eq!(set_monitor(json!({"on": true})), Ok(true));
        assert_eq!(set_muted(json!({"muted": true})), Ok(true));
        assert_eq!(set_muted(json!({})).unwrap_err(), "missing field `muted`");
    }

    #[test]
    fn the_messages_print_as_the_document_names_them() {
        let line = |message: Message| serde_json::from_str::<Value>(&Reply::Voice(message).to_line(5120.0)).unwrap();
        assert_eq!(
            line(Message::MicLevel { level: 41.7, gate_open: true, gate_gain: 1.0, threshold: 15.0, input_dbfs: Some(-38.25), output_dbfs: None }),
            json!({"mic_level": {"level": 41.70000076293945, "gate_open": true, "gate_gain": 1.0, "threshold": 15.0, "input_dbfs": -38.25, "output_dbfs": null, "t_ms": 5120.0}})
        );
        assert_eq!(line(Message::Connected { transport: "send" }), json!({"connected": {"transport": "send", "t_ms": 5120.0}}));
        assert_eq!(
            line(Message::IceState { state: IceState::Disconnected, transport: "receive" }),
            json!({"ice_state": {"state": "disconnected", "transport": "receive", "t_ms": 5120.0}})
        );
        assert_eq!(
            line(Message::IceRestart { transport: "send", outcome: "failed", reason: Some("not connected within 10000 ms".into()) }),
            json!({"ice_restart": {"transport": "send", "outcome": "failed", "reason": "not connected within 10000 ms", "t_ms": 5120.0}})
        );
        assert_eq!(line(Message::IceRestart { transport: "receive", outcome: "connected", reason: None }), json!({"ice_restart": {"transport": "receive", "outcome": "connected", "t_ms": 5120.0}}));
        assert_eq!(
            line(Message::Error { message: "add_sink: sink 41 is added already".into(), fatal: false, sink: Some(41) }),
            json!({"error": {"message": "add_sink: sink 41 is added already", "fatal": false, "sink": 41, "t_ms": 5120.0}})
        );
        assert_eq!(line(Message::Error { message: "x".into(), fatal: true, sink: None }), json!({"error": {"message": "x", "fatal": true, "t_ms": 5120.0}}));
        assert_eq!(line(Message::RemoteTalking { client: "1204998712233918464".into(), talking: true }), json!({"remote_talking": {"client": "1204998712233918464", "talking": true, "t_ms": 5120.0}}));
        assert_eq!(line(Message::MicDevice { state: "lost", id: Some("a".into()), name: None }), json!({"mic_device": {"state": "lost", "id": "a", "name": null, "t_ms": 5120.0}}));
        let hello = line(Message::Hello { protocol: 1, engine: "0.1.0", codecs: vec!["H264"], sources: vec!["file"], audio_backends: vec!["pipewire"], voice: HELLO, video: None });
        assert_eq!(hello["hello"]["voice"], json!({"opus": ["speech", "hifi"], "noise_suppression": ["off", "rnnoise", "standard"], "echo_reference": ["own", "loopback"]}));
        assert_eq!(hello["hello"]["audio_backends"], json!(["pipewire"]));

        let stats = line(Message::Stats(VoiceStats {
            ms_since_open: 12_004,
            capture: CaptureStats { overruns: 0, reopens: 0 },
            chain: ChainStats { erle_db: None, drift_ppm: None },
            mic: Some(MicOut { opus: "speech", muted: false, session: MicStats::default() }),
            receive: Some(ReceiveOut { ms_since_open: 1, dtls_version: None, sinks: vec![SinkOut::new(41, 7, AudioKind::Microphone, None)], video_sinks: Vec::new() }),
            speaker: Some(SpeakerOut { lead_ms: None, underruns: 0 }),
        }));
        let stats = &stats["stats"];
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<std::collections::BTreeSet<_>>();
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(keys(stats), names(&["ms_since_open", "capture", "chain", "mic", "receive", "speaker", "t_ms"]));
        assert_eq!(
            keys(&stats["mic"]),
            names(&[
                "opus", "muted", "ms_since_open", "dtls_version", "paused", "frames_encoded", "frames_sent", "dtx_frames_sent", "voice_frames_sent",
                "frames_skipped_dtx", "frames_dropped_capture", "frames_dropped_stale", "frames_dropped_encryption", "packets_sent", "bytes_sent",
                "bitrate_bps", "encoder_bitrate_bps", "loss_fraction", "packets_lost", "jitter_ms", "rtt_ms", "capture_delay_ms_median", "encode_ms_median",
            ])
        );
        assert_eq!(
            keys(&stats["receive"]["sinks"][0]),
            names(&[
                "sink", "client", "kind", "stream_key", "packets", "bytes", "loss_fraction", "nacks", "decrypt_drops", "lost", "fec_recovered", "concealed_ms",
                "delay_ms", "target_delay_ms", "jitter_ms", "underruns", "sync_hold_ms",
            ])
        );
        assert_eq!(keys(&stats["receive"]["sinks"][0]["decrypt_drops"]), names(&["no_key", "auth", "replay", "no_trailer", "malformed"]));
        assert_eq!(keys(&stats["speaker"]), names(&["lead_ms", "underruns"]));
        assert_eq!(stats["receive"]["video_sinks"], json!([]));
        assert_eq!(stats["receive"]["sinks"][0]["stream_key"], Value::Null);
        assert_eq!(stats["receive"]["sinks"][0]["sync_hold_ms"], Value::Null);
    }

    #[test]
    fn open_voice_says_whether_the_call_receives_pictures_and_must_say_it() {
        assert!(open_voice(open_voice_example()).unwrap().video);
        let mut body = open_voice_example();
        body["video"] = json!(false);
        assert!(!open_voice(body).unwrap().video);
        let mut body = open_voice_example();
        body.as_object_mut().unwrap().remove("video");
        assert_eq!(open_voice(body).unwrap_err(), "missing field `video`");
        let mut body = open_voice_example();
        body["video"] = json!(1);
        assert_eq!(open_voice(body).unwrap_err(), "the fields do not fit the message");
    }

    #[test]
    fn an_audio_sink_is_a_microphone_or_a_streams_sound_with_its_key() {
        let sound = add_sink(json!({"sink": 58, "client": "1204998712233918464", "kind": "stream_audio", "stream_key": "1204998712233918464:3:screen",
            "rtp_parameters": {"mid": "7"}, "gain": 0.8, "muted": false}))
        .unwrap();
        assert_eq!((sound.sink, sound.kind, sound.stream_key.as_deref(), sound.gain), (58, AudioKind::StreamAudio, Some("1204998712233918464:3:screen"), 0.8));
        let body = |kind: &str, key: Value| json!({"sink": 1, "client": "1", "kind": kind, "stream_key": key, "rtp_parameters": {}});
        assert_eq!(add_sink(body("stream_audio", Value::Null)).unwrap_err(), "stream_key is required with kind stream_audio");
        assert_eq!(add_sink(body("stream_audio", json!(""))).unwrap_err(), "stream_key is required with kind stream_audio");
        assert_eq!(add_sink(body("microphone", json!("k"))).unwrap_err(), "stream_key is not for kind microphone");
        assert_eq!(add_sink(body("microphone", Value::Null)).unwrap().stream_key, None);
        assert_eq!(add_sink(body("webcam", Value::Null)).unwrap_err(), "kind is neither microphone nor stream_audio");
        assert_eq!(add_sink(json!({"sink": 1, "client": "1", "rtp_parameters": {}})).unwrap_err(), "missing field `kind`");
    }

    #[test]
    fn a_video_sink_is_a_webcam_or_a_stream_with_its_key() {
        let stream = add_video_sink(json!({"sink": 57, "client": "1204998712233918464", "kind": "stream", "stream_key": "s", "rtp_parameters": {"mid": "6"}})).unwrap();
        assert_eq!((stream.sink, stream.client, stream.kind, stream.stream_key.as_deref()), (57, 1_204_998_712_233_918_464, VideoKind::Stream, Some("s")));
        assert_eq!(stream.rtp_parameters["mid"], "6");
        let webcam = add_video_sink(json!({"sink": 61, "client": "1", "kind": "webcam", "rtp_parameters": {}})).unwrap();
        assert_eq!((webcam.kind, webcam.stream_key), (VideoKind::Webcam, None));
        let body = |kind: &str, key: Value| json!({"sink": 1, "client": "1", "kind": kind, "stream_key": key, "rtp_parameters": {}});
        assert_eq!(add_video_sink(body("stream", Value::Null)).unwrap_err(), "stream_key is required with kind stream");
        assert_eq!(add_video_sink(body("webcam", json!("s"))).unwrap_err(), "stream_key is not for kind webcam");
        assert_eq!(add_video_sink(body("stream_audio", json!("s"))).unwrap_err(), "kind is neither webcam nor stream");
        assert_eq!(add_video_sink(json!({"sink": 0, "client": "1", "kind": "webcam", "rtp_parameters": {}})).unwrap_err(), "sink is not in 1 to 2^32 - 1");
        assert_eq!(add_video_sink(json!({"sink": 1, "client": "x", "kind": "webcam", "rtp_parameters": {}})).unwrap_err(), "client is not a client id");
        assert_eq!(add_video_sink(json!({"sink": 1, "client": "1", "kind": "webcam"})).unwrap_err(), "missing field `rtp_parameters`");
    }

    #[test]
    fn a_streams_sound_its_bus_and_the_test_hook_read() {
        assert_eq!(set_sink_audio(json!({"sink": 58, "gain": 0.5, "muted": false})), Ok(SetSinkAudio { sink: 58, gain: Some(0.5), muted: Some(false) }));
        assert_eq!(set_sink_audio(json!({"sink": 58})), Ok(SetSinkAudio { sink: 58, gain: None, muted: None }));
        assert_eq!(set_sink_audio(json!({"sink": 58, "gain": 2.5})).unwrap_err(), "gain is not in 0 to 2");
        assert_eq!(set_sink_audio(json!({"gain": 1})).unwrap_err(), "missing field `sink`");
        assert_eq!(set_stream_bus(json!({"gain": 0.3, "ramp_ms": 150})), Ok(SetStreamBus { gain: 0.3, ramp_ms: 150.0 }));
        assert_eq!(set_stream_bus(json!({"gain": 1.01, "ramp_ms": 150})).unwrap_err(), "gain is not in 0 to 1");
        assert_eq!(set_stream_bus(json!({"gain": 1, "ramp_ms": 10_001})).unwrap_err(), "ramp_ms is not in 0 to 10000");
        assert_eq!(set_stream_bus(json!({"gain": 1})).unwrap_err(), "missing field `ramp_ms`");
        assert_eq!(test_fail_video(json!({"sink": 57, "part": "hardware"})), Ok(TestFailVideo { sink: 57, part: FailPart::Hardware }));
        assert_eq!(test_fail_video(json!({"sink": 57, "part": "sink"})), Ok(TestFailVideo { sink: 57, part: FailPart::Sink }));
        assert_eq!(test_fail_video(json!({"sink": 57, "part": "decoder"})).unwrap_err(), "part is neither hardware nor sink");
    }

    #[test]
    fn the_video_messages_and_rows_print_as_the_document_names_them() {
        let line = |message: Message| serde_json::from_str::<Value>(&Reply::Voice(message).to_line(15231.8)).unwrap();
        assert_eq!(
            line(Message::VideoSinkOpened { sink: 57, codec: "AV1", decoder: "av1 (vaapi)".into(), hardware: true }),
            json!({"video_sink_opened": {"sink": 57, "codec": "AV1", "decoder": "av1 (vaapi)", "hardware": true, "t_ms": 15231.8}})
        );
        assert_eq!(
            line(Message::VideoSinkFailed { sink: 57, reason: "decoder", message: "libdav1d: decode: Invalid data".into() }),
            json!({"video_sink_failed": {"sink": 57, "reason": "decoder", "message": "libdav1d: decode: Invalid data", "t_ms": 15231.8}})
        );
        let video = VideoHello { decode: vec![CodecDecode { codec: "H264", hardware: true, software: true }], surfaces: true };
        let hello = line(Message::Hello { protocol: 1, engine: "0.1.0", codecs: vec!["H264"], sources: vec![], audio_backends: vec![], voice: HELLO, video: Some(video) });
        assert_eq!(hello["hello"]["video"], json!({"decode": [{"codec": "H264", "hardware": true, "software": true}], "surfaces": true}));
        assert_eq!(serde_json::to_value(VideoHello::unanswered()).unwrap(), json!({"decode": [{"codec": "H264", "hardware": false, "software": true}], "surfaces": false}));

        let row = VideoSinkOut {
            sink: 57,
            client: "1204998712233918464".into(),
            kind: "stream",
            stream_key: Some("s".into()),
            codec: "AV1",
            decoder: Some("av1 (vaapi)".into()),
            hardware: Some(true),
            failed: Failed::No,
            width: Some(1920),
            height: Some(1080),
            packets: 1,
            bytes: 2,
            bitrate_bps: 3,
            packets_lost: 0,
            loss_fraction: Some(0.0),
            nacks: 2,
            plis: 1,
            key_frames: 1,
            decrypt_drops: DecryptDrops::default(),
            frames_received: 598,
            frames_decoded: 598,
            frames_presented: 597,
            frames_dropped: FramesDropped { late: 1, ..FramesDropped::default() },
            received_fps: 60.0,
            decoded_fps: 60.0,
            presented_fps: 60.0,
            jitter_ms: 4.2,
            buffer_delay_ms: Some(21.7),
            decode_ms_median: Some(2.1),
            decode_ms_max: Some(3.8),
            sync_offset_ms: Some(3.0),
            surfaces_held: 2,
        };
        let value = serde_json::to_value(&row).unwrap();
        let keys: std::collections::BTreeSet<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
        // Every field of the document's row, and no other.
        assert_eq!(
            keys,
            [
                "sink", "client", "kind", "stream_key", "codec", "decoder", "hardware", "failed", "width", "height", "packets", "bytes", "bitrate_bps",
                "packets_lost", "loss_fraction", "nacks", "plis", "key_frames", "decrypt_drops", "frames_received", "frames_decoded", "frames_presented",
                "frames_dropped", "received_fps", "decoded_fps", "presented_fps", "jitter_ms", "buffer_delay_ms", "decode_ms_median", "decode_ms_max",
                "sync_offset_ms", "surfaces_held",
            ]
            .into()
        );
        assert_eq!(value["frames_dropped"], json!({"incomplete": 0, "behind": 0, "decode": 0, "late": 1, "no_surface": 0}));
        assert_eq!(value["failed"], false);
        assert_eq!(serde_json::to_value(VideoSinkOut { failed: Failed::Reason("surfaces"), ..row }).unwrap()["failed"], "surfaces");
    }
}
