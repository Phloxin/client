// What the engine reads from the node's JSON and what it signals back: payload types and header
// extension ids from the router's capabilities, the transport's ICE and DTLS parameters, and the
// RTP parameters for `CreateSource`.

use std::net::{IpAddr, SocketAddr};

use serde_json::{Value, json};

use crate::{
    Error, VideoCodec,
    av1::DEPENDENCY_DESCRIPTOR_URI,
    recv::RecvCodec,
};

/// The mid of the first stream. The stream after each codec change takes the next number.
pub(crate) const MID: &str = "0";
/// The mid of the stream's first audio, apart from the video streams' numbers, the same across codec
/// changes.
pub(crate) const AUDIO_MID: &str = "a0";

/// The mid of the audio after `before` others on the transport.
pub(crate) fn audio_mid(before: u32) -> String {
    format!("a{before}")
}

/// Whether a mid is an audio's: the video streams' are numbers.
pub(crate) fn is_audio_mid(mid: &str) -> bool {
    mid.starts_with('a')
}

/// A camera's two simulcast layers, the lowest first, as the node counts them: the rid, and the
/// ceiling signalled for it in bits per second.
pub(crate) const LAYERS: [(&str, u64); 2] = [("r0", 300_000), ("r1", 2_500_000)];

const URI_MID: &str = "urn:ietf:params:rtp-hdrext:sdes:mid";
const URI_RID: &str = "urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id";
const URI_REPAIRED_RID: &str = "urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id";
const URI_ABS_SEND_TIME: &str = "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time";
const URI_TWCC: &str = "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01";
const URI_AUDIO_LEVEL: &str = "urn:ietf:params:rtp-hdrext:ssrc-audio-level";

/// What the engine and the signalled RTP parameters must agree on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Wire {
    pub codec: VideoCodec,
    pub pt: u8,
    pub rtx_pt: u8,
    pub mid_id: u8,
    pub abs_send_time_id: u8,
    pub twcc_id: u8,
    /// The ids of the rid extensions, which simulcast layers carry, `None` for one the router does
    /// not list: a layer is known by its SSRC then.
    pub rid_id: Option<u8>,
    pub repaired_rid_id: Option<u8>,
    pub format: Format,
    codec_parameters: Value,
    rtcp_feedback: Value,
}

/// The codec's own parameters, as the router gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    H264 { profile_level_id: u32 },
    /// The Dependency Descriptor's extension id comes with AV1.
    Av1 { profile: u8, level_idx: u8, tier: u8, dependency_descriptor_id: u8 },
}

/// An AV1 parameter of the router's codec (`profile`, `level-idx`, `tier`), a number or a
/// numeric string. Absent, the value the AV1 RTP specification infers ("SDP Parameters").
fn av1_parameter(parameters: &Value, name: &str, absent: u8) -> Result<u8, Error> {
    let value = &parameters[name];
    if value.is_null() {
        return Ok(absent);
    }
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .and_then(|v| u8::try_from(v).ok())
        .ok_or_else(|| Error::invalid(format!("AV1 has no usable {name}")))
}

fn payload_type(codec: &Value, what: &str) -> Result<u8, Error> {
    codec["preferredPayloadType"]
        .as_u64()
        .filter(|pt| *pt < 128)
        .map(|pt| pt as u8)
        .ok_or_else(|| Error::invalid(format!("{what} has no usable preferredPayloadType")))
}

fn is_mime(codec: &Value, mime: &str) -> bool {
    codec["mimeType"].as_str().is_some_and(|m| m.eq_ignore_ascii_case(mime))
}

/// An H264 entry's `profile-level-id`, a hex string.
fn profile_level_id(codec: &Value) -> Option<u32> {
    codec["parameters"]["profile-level-id"].as_str().and_then(|s| u32::from_str_radix(s, 16).ok())
}

/// Whether an H264 entry's `profile-level-id` is High: profile_idc 0x64, without the constraint
/// flags 0x0c of Constrained High, which the node does not pair with High.
fn is_h264_high(codec: &Value) -> bool {
    profile_level_id(codec).is_some_and(|id| id >> 16 == 0x64 && (id >> 8) & 0x0c != 0x0c)
}

impl Wire {
    /// The entry of `codec` and its RTX in the router's capabilities. The router lists H264 once
    /// for each profile: `H264High` takes the High entry, `H264` the first that is not High.
    pub fn from_router_capabilities(caps: &Value, codec: VideoCodec) -> Result<Self, Error> {
        let name = codec.name();
        let codecs = caps["codecs"]
            .as_array()
            .ok_or_else(|| Error::invalid("router capabilities have no codecs"))?;
        let entry = codecs
            .iter()
            .find(|c| {
                is_mime(c, codec.mime())
                    && match codec {
                        VideoCodec::H264 => !is_h264_high(c),
                        VideoCodec::H264High => is_h264_high(c),
                        VideoCodec::Av1 => true,
                    }
            })
            .ok_or_else(|| match codec {
                VideoCodec::H264High => Error::invalid("router has no H264High (no H264 entry with a High profile-level-id)"),
                VideoCodec::H264 | VideoCodec::Av1 => Error::invalid(format!("router has no {name}")),
            })?;
        let pt = payload_type(entry, name)?;
        let rtx = codecs
            .iter()
            .find(|c| is_mime(c, "video/rtx") && c["parameters"]["apt"].as_u64() == Some(pt as u64))
            .ok_or_else(|| Error::invalid(format!("router has no RTX for {name}")))?;
        let rtx_pt = payload_type(rtx, "RTX")?;

        let extensions = caps["headerExtensions"]
            .as_array()
            .ok_or_else(|| Error::invalid("router capabilities have no headerExtensions"))?;
        let ext_id = |uri: &str| {
            extensions
                .iter()
                .find(|e| e["uri"] == uri && e["kind"] == "video")
                .and_then(|e| e["preferredId"].as_u64())
                // One-byte header extension ids, which str0m takes as 1 to 14.
                .filter(|id| (1..=14).contains(id))
                .map(|id| id as u8)
                .ok_or_else(|| Error::invalid(format!("router lacks header extension {uri}")))
        };

        let parameters = &entry["parameters"];
        let format = match codec {
            VideoCodec::H264 | VideoCodec::H264High => Format::H264 {
                profile_level_id: profile_level_id(entry).ok_or_else(|| Error::invalid("H264 has no usable profile-level-id"))?,
            },
            VideoCodec::Av1 => Format::Av1 {
                profile: av1_parameter(parameters, "profile", 0)?,
                level_idx: av1_parameter(parameters, "level-idx", 5)?,
                tier: av1_parameter(parameters, "tier", 0)?,
                // mediasoup finds AV1 key frames only through it.
                dependency_descriptor_id: ext_id(DEPENDENCY_DESCRIPTOR_URI)?,
            },
        };

        Ok(Wire {
            codec,
            pt,
            rtx_pt,
            mid_id: ext_id(URI_MID)?,
            abs_send_time_id: ext_id(URI_ABS_SEND_TIME)?,
            twcc_id: ext_id(URI_TWCC)?,
            rid_id: video_ext_id(extensions, URI_RID),
            repaired_rid_id: video_ext_id(extensions, URI_REPAIRED_RID),
            format,
            codec_parameters: parameters.clone(),
            rtcp_feedback: entry["rtcpFeedback"].clone(),
        })
    }

    /// The RTP parameters a client sends in `CreateSource`, for the stream on `mid`.
    pub fn rtp_parameters(&self, mid: &str, ssrc: u32, rtx_ssrc: u32, cname: &str) -> Value {
        let mut extensions = vec![
            json!({ "uri": URI_MID, "id": self.mid_id, "encrypt": false, "parameters": {} }),
            json!({ "uri": URI_ABS_SEND_TIME, "id": self.abs_send_time_id, "encrypt": false, "parameters": {} }),
            json!({ "uri": URI_TWCC, "id": self.twcc_id, "encrypt": false, "parameters": {} }),
        ];
        if let Format::Av1 { dependency_descriptor_id, .. } = self.format {
            extensions.push(json!({ "uri": DEPENDENCY_DESCRIPTOR_URI, "id": dependency_descriptor_id, "encrypt": false, "parameters": {} }));
        }
        json!({
            "mid": mid,
            "codecs": [
                {
                    "mimeType": self.codec.mime(),
                    "payloadType": self.pt,
                    "clockRate": 90000,
                    "parameters": self.codec_parameters,
                    "rtcpFeedback": self.rtcp_feedback,
                },
                {
                    "mimeType": "video/rtx",
                    "payloadType": self.rtx_pt,
                    "clockRate": 90000,
                    "parameters": { "apt": self.pt },
                    "rtcpFeedback": [],
                },
            ],
            "headerExtensions": extensions,
            "encodings": [ { "ssrc": ssrc, "rtx": { "ssrc": rtx_ssrc } } ],
            "rtcp": { "cname": cname, "reducedSize": true },
        })
    }

    /// The same for a stream sent in simulcast layers, or one of them alone: `encodings` (rid, SSRC,
    /// RTX SSRC), the lowest first, which is how the node numbers its spatial layers.
    pub fn layered_rtp_parameters(&self, mid: &str, encodings: impl Iterator<Item = (&'static str, u32, u32)>, cname: &str) -> Value {
        let encodings: Vec<Value> = encodings
            .map(|(rid, ssrc, rtx_ssrc)| {
                let mut encoding = json!({ "rid": rid, "ssrc": ssrc, "rtx": { "ssrc": rtx_ssrc } });
                if let Some((_, ceiling)) = LAYERS.iter().find(|(layer, _)| *layer == rid) {
                    encoding["maxBitrate"] = json!(ceiling);
                }
                encoding
            })
            .collect();
        let mut parameters = self.rtp_parameters(mid, 0, 0, cname);
        parameters["encodings"] = Value::Array(encodings);
        if let Some(extensions) = parameters["headerExtensions"].as_array_mut() {
            let rids = [(URI_RID, self.rid_id), (URI_REPAIRED_RID, self.repaired_rid_id)];
            extensions.extend(rids.into_iter().filter_map(|(uri, id)| id.map(|id| json!({ "uri": uri, "id": id, "encrypt": false, "parameters": {} }))));
        }
        parameters
    }
}

/// What the engine and the audio's signalled RTP parameters must agree on: the router's Opus entry
/// and its audio header extensions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AudioWire {
    pub pt: u8,
    pub bitrate: u32,
    pub ptime_ms: u8,
    /// The ids of the extensions str0m writes on audio packets that the router lists for audio,
    /// `None` for one it does not list (abs-send-time, on mediasoup's routers).
    pub mid_id: Option<u8>,
    pub abs_send_time_id: Option<u8>,
    pub twcc_id: Option<u8>,
    /// The router's other audio extensions by URI and id: nothing writes them, but none may share
    /// an id with the extensions str0m writes on every packet.
    other_ids: Vec<(String, u64)>,
    /// Of the router's feedback for Opus only transport-cc: nothing can answer a NACK for audio
    /// (no RTX for Opus).
    rtcp_feedback: Value,
}

/// The router's 48 kHz stereo Opus entry, its payload type and the router's header extensions.
fn router_opus(caps: &Value) -> Result<(&Value, u8, &[Value]), Error> {
    let codecs = caps["codecs"]
        .as_array()
        .ok_or_else(|| Error::invalid("router capabilities have no codecs"))?;
    let entry = codecs
        .iter()
        .find(|c| is_mime(c, "audio/opus") && c["clockRate"].as_u64() == Some(48_000) && c["channels"].as_u64() == Some(2))
        .ok_or_else(|| Error::invalid("router has no 48 kHz stereo Opus"))?;
    let pt = payload_type(entry, "Opus")?;
    let extensions = caps["headerExtensions"]
        .as_array()
        .ok_or_else(|| Error::invalid("router capabilities have no headerExtensions"))?;
    Ok((entry, pt, extensions))
}

/// The payload type of the router's 48 kHz stereo Opus, if it has one.
pub(crate) fn opus_payload_type(caps: &Value) -> Option<u8> {
    router_opus(caps).ok().map(|(_, pt, _)| pt)
}

/// The id the router gives `uri` for audio, if it lists it with a one-byte id.
fn audio_ext_id(extensions: &[Value], uri: &str) -> Option<u8> {
    extensions
        .iter()
        .find(|e| e["uri"] == uri && e["kind"] == "audio")
        .and_then(|e| e["preferredId"].as_u64())
        .filter(|id| (1..=14).contains(id))
        .map(|id| id as u8)
}

impl AudioWire {
    /// The router's 48 kHz stereo Opus entry, sent at `bitrate` in packets of `ptime_ms`.
    pub fn from_router_capabilities(caps: &Value, bitrate: u32, ptime_ms: u8) -> Result<Self, Error> {
        let (entry, pt, extensions) = router_opus(caps)?;
        let ext_id = |uri: &str| audio_ext_id(extensions, uri);
        let rtcp_feedback = entry["rtcpFeedback"]
            .as_array()
            .map(|feedback| feedback.iter().filter(|f| f["type"] == "transport-cc").cloned().collect())
            .unwrap_or_default();
        Ok(AudioWire {
            pt,
            bitrate,
            ptime_ms,
            mid_id: ext_id(URI_MID),
            abs_send_time_id: ext_id(URI_ABS_SEND_TIME),
            twcc_id: ext_id(URI_TWCC),
            other_ids: extensions
                .iter()
                .filter(|e| e["kind"] == "audio" && ![URI_MID, URI_ABS_SEND_TIME, URI_TWCC].iter().any(|uri| e["uri"] == *uri))
                .filter_map(|e| Some((e["uri"].as_str()?.to_string(), e["preferredId"].as_u64()?)))
                .collect(),
            rtcp_feedback: Value::Array(rtcp_feedback),
        })
    }

    /// str0m has one extension map for every media, the video's: an audio extension the router
    /// numbers differently would go out under the video's id, and str0m's extensions would go out
    /// on audio packets under an id the router gives another audio extension.
    pub fn check_extensions(&self, video: &Wire) -> Result<(), Error> {
        for (uri, audio, video) in [
            (URI_MID, self.mid_id, video.mid_id),
            (URI_ABS_SEND_TIME, self.abs_send_time_id, video.abs_send_time_id),
            (URI_TWCC, self.twcc_id, video.twcc_id),
        ] {
            if audio.is_some_and(|id| id != video) {
                return Err(Error::invalid(format!("router numbers {uri} {} for audio and {video} for video", audio.unwrap_or_default())));
            }
        }
        for (uri, id) in &self.other_ids {
            for (written, video) in [(URI_MID, video.mid_id), (URI_ABS_SEND_TIME, video.abs_send_time_id), (URI_TWCC, video.twcc_id)] {
                if *id == u64::from(video) {
                    return Err(Error::invalid(format!("router numbers {uri} {id} for audio, the id of {written} on every packet")));
                }
            }
        }
        Ok(())
    }

    /// The RTP parameters a client sends in `CreateSource` for the transport's first audio.
    pub fn rtp_parameters(&self, ssrc: u32, cname: &str) -> Value {
        self.rtp_parameters_on(AUDIO_MID, ssrc, cname)
    }

    /// The same for an audio on `mid`.
    pub fn rtp_parameters_on(&self, mid: &str, ssrc: u32, cname: &str) -> Value {
        let extensions: Vec<Value> = [(URI_MID, self.mid_id), (URI_ABS_SEND_TIME, self.abs_send_time_id), (URI_TWCC, self.twcc_id)]
            .into_iter()
            .filter_map(|(uri, id)| id.map(|id| json!({ "uri": uri, "id": id, "encrypt": false, "parameters": {} })))
            .collect();
        json!({
            "mid": mid,
            "codecs": [
                {
                    "mimeType": "audio/opus",
                    "payloadType": self.pt,
                    "clockRate": 48000,
                    "channels": 2,
                    "parameters": {
                        "stereo": 1,
                        "sprop-stereo": 1,
                        "useinbandfec": 1,
                        "usedtx": 0,
                        "maxaveragebitrate": self.bitrate,
                        "maxplaybackrate": 48000,
                        "ptime": self.ptime_ms,
                    },
                    "rtcpFeedback": self.rtcp_feedback,
                },
            ],
            "headerExtensions": extensions,
            "encodings": [ { "ssrc": ssrc } ],
            "rtcp": { "cname": cname, "reducedSize": true },
        })
    }
}

/// What a microphone session and its signalled RTP parameters must agree on: the router's Opus
/// entry and the audio extensions it writes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MicWire {
    pub pt: u8,
    /// The router's audio ids of the extensions the session writes, `None` for one the router
    /// does not list for audio: the mid, the transport-wide sequence number, and the level of each
    /// packet, which the node's speaking detection reads.
    pub mid_id: Option<u8>,
    pub twcc_id: Option<u8>,
    pub audio_level_id: Option<u8>,
    /// Of the router's feedback for Opus only transport-cc: the session answers no NACK (str0m
    /// resends only through RTX, and Opus has none).
    rtcp_feedback: Value,
}

/// How the microphone's Opus is signalled in its RTP parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MicCodec {
    pub bitrate: u32,
    pub ptime_ms: u8,
    pub stereo: bool,
    pub fec: bool,
    pub dtx: bool,
}

impl MicWire {
    pub fn from_router_capabilities(caps: &Value) -> Result<Self, Error> {
        let (entry, pt, extensions) = router_opus(caps)?;
        let ext_id = |uri: &str| audio_ext_id(extensions, uri);
        let twcc_id = ext_id(URI_TWCC);
        let rtcp_feedback = match twcc_id {
            Some(_) => entry["rtcpFeedback"]
                .as_array()
                .map(|feedback| feedback.iter().filter(|f| f["type"] == "transport-cc").cloned().collect())
                .unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(MicWire { pt, mid_id: ext_id(URI_MID), twcc_id, audio_level_id: ext_id(URI_AUDIO_LEVEL), rtcp_feedback: Value::Array(rtcp_feedback) })
    }

    /// The RTP parameters a client sends in `CreateSource` for its microphone: the Opus parameters
    /// as the Electron client's mediasoup-client signals them for its microphone profile, which
    /// tell receivers what the stream is (the bitrate is the encoding's ceiling).
    pub fn rtp_parameters(&self, mid: &str, ssrc: u32, cname: &str, codec: MicCodec) -> Value {
        let extensions: Vec<Value> = [(URI_MID, self.mid_id), (URI_AUDIO_LEVEL, self.audio_level_id), (URI_TWCC, self.twcc_id)]
            .into_iter()
            .filter_map(|(uri, id)| id.map(|id| json!({ "uri": uri, "id": id, "encrypt": false, "parameters": {} })))
            .collect();
        json!({
            "mid": mid,
            "codecs": [
                {
                    "mimeType": "audio/opus",
                    "payloadType": self.pt,
                    "clockRate": 48000,
                    "channels": 2,
                    "parameters": {
                        "minptime": 10,
                        "useinbandfec": u8::from(codec.fec),
                        "sprop-stereo": u8::from(codec.stereo),
                        "usedtx": u8::from(codec.dtx),
                        "ptime": codec.ptime_ms,
                    },
                    "rtcpFeedback": self.rtcp_feedback,
                },
            ],
            "headerExtensions": extensions,
            "encodings": [ { "ssrc": ssrc, "maxBitrate": codec.bitrate } ],
            "rtcp": { "cname": cname, "reducedSize": true },
        })
    }
}

/// What a receiving session and its consumers' RTP parameters must agree on: str0m takes its codecs
/// and header extension ids when it is built, before any consumer exists, and the node's consumers
/// take the router's.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecvWire {
    /// The router's Opus.
    pub pt: u8,
    /// The audio ids of the extensions str0m reads on what it receives, `None` for one the router
    /// does not list for audio: the mid, the transport-wide sequence number its congestion
    /// control feedback is made from, and the sender's audio level, handed out with each packet.
    pub mid_id: Option<u8>,
    pub twcc_id: Option<u8>,
    pub audio_level_id: Option<u8>,
}

impl RecvWire {
    pub fn from_router_capabilities(caps: &Value) -> Result<Self, Error> {
        let (_, pt, extensions) = router_opus(caps)?;
        Ok(RecvWire {
            pt,
            mid_id: audio_ext_id(extensions, URI_MID),
            twcc_id: audio_ext_id(extensions, URI_TWCC),
            audio_level_id: audio_ext_id(extensions, URI_AUDIO_LEVEL),
        })
    }
}

/// The codec parameters str0m is given for a video entry of the router.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecvFormat {
    H264 { profile_level_id: u32 },
    Vp9,
    Av1 { profile: u8, level_idx: u8, tier: u8 },
}

/// One of the router's video entries a receiving session takes, with its RTX.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RouterVideoCodec {
    pub codec: RecvCodec,
    pub pt: u8,
    pub rtx_pt: u8,
    pub format: RecvFormat,
}

/// The router's video ids of the extensions a receiving session reads on pictures (`None` for one
/// the router does not list for video): the mid, the transport-wide sequence number, the absolute
/// send time, and the Dependency Descriptor, which is held so that no other extension is read
/// under its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VideoExtensionIds {
    pub mid_id: Option<u8>,
    pub twcc_id: Option<u8>,
    pub abs_send_time_id: Option<u8>,
    pub dependency_descriptor_id: Option<u8>,
}

/// What a receiving session that receives pictures and its video consumers must agree on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecvVideoWire {
    /// The router's H264 (Baseline and High, packetization mode 1), VP9 (profile 0) and AV1
    /// (profile 0) entries that have their RTX. VP8 is not received.
    pub codecs: Vec<RouterVideoCodec>,
    /// `Err` when the router numbers an extension for video apart from audio, or gives one id to two
    /// of them: str0m has one extension map for every media, so the audio's are kept and every
    /// video sink is refused.
    pub extensions: Result<VideoExtensionIds, String>,
}

/// The id the router gives `uri` for video, if it lists it with a one-byte id.
fn video_ext_id(extensions: &[Value], uri: &str) -> Option<u8> {
    extensions
        .iter()
        .find(|e| e["uri"] == uri && e["kind"] == "video")
        .and_then(|e| e["preferredId"].as_u64())
        .filter(|id| (1..=14).contains(id))
        .map(|id| id as u8)
}

/// A codec parameter that is a number, or a numeric string; `absent` when the entry has none.
fn numeric_parameter(parameters: &Value, name: &str, absent: u64) -> Option<u64> {
    let value = &parameters[name];
    if value.is_null() {
        return Some(absent);
    }
    value.as_u64().or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

/// What a video codec entry is as far as receiving goes: the codec, or why it is not received.
fn received_codec(entry: &Value) -> Result<RecvCodec, String> {
    let mime = entry["mimeType"].as_str().unwrap_or_default();
    let parameters = &entry["parameters"];
    if mime.eq_ignore_ascii_case("video/H264") {
        match numeric_parameter(parameters, "packetization-mode", 0) {
            Some(1) => Ok(if is_h264_high(entry) { RecvCodec::H264High } else { RecvCodec::H264 }),
            mode => Err(format!("H264 in packetization-mode {} is not received here", mode.map_or_else(|| parameters["packetization-mode"].to_string(), |m| m.to_string()))),
        }
    } else if mime.eq_ignore_ascii_case("video/VP9") {
        match numeric_parameter(parameters, "profile-id", 0) {
            Some(0) => Ok(RecvCodec::Vp9),
            _ => Err(format!("VP9 profile {} is not received here", parameters["profile-id"])),
        }
    } else if mime.eq_ignore_ascii_case("video/AV1") {
        match numeric_parameter(parameters, "profile", 0) {
            Some(0) => Ok(RecvCodec::Av1),
            _ => Err(format!("AV1 profile {} is not received here", parameters["profile"])),
        }
    } else if mime.eq_ignore_ascii_case("video/VP8") {
        Err("VP8 is not received here".into())
    } else if mime.eq_ignore_ascii_case("video/H265") {
        Err("H265 is not received here".into())
    } else {
        Err(format!("{mime:?} is not received here"))
    }
}

impl RecvVideoWire {
    /// The router's video entries and extension ids, beside `audio`'s. Never an error: a router
    /// with none of them takes no video codec, and every video sink is refused.
    pub fn from_router_capabilities(caps: &Value, audio: &RecvWire) -> Self {
        let empty = Vec::new();
        let codecs = caps["codecs"].as_array().unwrap_or(&empty);
        let mut taken = Vec::new();
        for entry in codecs.iter().filter(|c| c["kind"] == "video" || c["mimeType"].as_str().is_some_and(|m| m.starts_with("video/"))) {
            let Ok(codec) = received_codec(entry) else {
                continue;
            };
            let Ok(pt) = payload_type(entry, codec.name()) else {
                continue;
            };
            let Some(rtx_pt) = codecs
                .iter()
                .find(|c| is_mime(c, "video/rtx") && c["parameters"]["apt"].as_u64() == Some(u64::from(pt)))
                .and_then(|rtx| payload_type(rtx, "RTX").ok())
            else {
                continue;
            };
            let parameters = &entry["parameters"];
            let format = match codec {
                RecvCodec::H264 | RecvCodec::H264High => match profile_level_id(entry) {
                    Some(profile_level_id) => RecvFormat::H264 { profile_level_id },
                    None => continue,
                },
                RecvCodec::Vp9 => RecvFormat::Vp9,
                RecvCodec::Av1 => match (av1_parameter(parameters, "profile", 0), av1_parameter(parameters, "level-idx", 5), av1_parameter(parameters, "tier", 0)) {
                    (Ok(profile), Ok(level_idx), Ok(tier)) => RecvFormat::Av1 { profile, level_idx, tier },
                    _ => continue,
                },
                RecvCodec::H265 => continue,
            };
            taken.push(RouterVideoCodec { codec, pt, rtx_pt, format });
        }

        let extensions = caps["headerExtensions"].as_array().unwrap_or(&empty);
        let ids = VideoExtensionIds {
            mid_id: video_ext_id(extensions, URI_MID),
            twcc_id: video_ext_id(extensions, URI_TWCC),
            abs_send_time_id: video_ext_id(extensions, URI_ABS_SEND_TIME),
            dependency_descriptor_id: video_ext_id(extensions, DEPENDENCY_DESCRIPTOR_URI),
        };
        RecvVideoWire { codecs: taken, extensions: ids.fit(audio).map(|()| ids) }
    }

    /// The taken entry on payload type `pt`.
    pub fn codec(&self, pt: u8) -> Option<&RouterVideoCodec> {
        self.codecs.iter().find(|c| c.pt == pt)
    }
}

impl VideoExtensionIds {
    /// The extensions a session that receives pictures reads, by URI, with the ids of both kinds.
    fn read(&self) -> [(&'static str, Option<u8>); 4] {
        [(URI_MID, self.mid_id), (URI_TWCC, self.twcc_id), (URI_ABS_SEND_TIME, self.abs_send_time_id), (DEPENDENCY_DESCRIPTOR_URI, self.dependency_descriptor_id)]
    }

    /// Whether one extension map holds these beside `audio`'s: no URI under two ids, no id for
    /// two URIs.
    fn fit(&self, audio: &RecvWire) -> Result<(), String> {
        let all: Vec<(&str, u8)> = [(URI_MID, audio.mid_id), (URI_TWCC, audio.twcc_id), (URI_AUDIO_LEVEL, audio.audio_level_id)]
            .into_iter()
            .chain(self.read())
            .filter_map(|(uri, id)| Some((uri, id?)))
            .collect();
        for (n, (uri, id)) in all.iter().enumerate() {
            for (other_uri, other_id) in &all[n + 1..] {
                if uri == other_uri && id != other_id {
                    return Err(format!("the router numbers {uri} {id} for audio and {other_id} for video"));
                }
                if uri != other_uri && id == other_id {
                    return Err(format!("the router gives id {id} to {uri} and to {other_uri}"));
                }
            }
        }
        Ok(())
    }

    /// The URIs str0m reads and their ids, audio's and video's, in one list.
    pub fn with_audio(&self, audio: &RecvWire) -> Vec<(&'static str, Option<u8>)> {
        let mut read = self.read().to_vec();
        read.push((URI_AUDIO_LEVEL, audio.audio_level_id));
        read
    }
}

/// How a consumer's `scalabilityMode` reads: `L<spatial>T<temporal>` (SVC: spatial layers within
/// each picture) or `S<streams>T<temporal>` (simulcast, which a consumer of the node receives one
/// stream of at a time), with any suffix after.
fn scalability_mode(mode: &str) -> Option<(char, u8, u8)> {
    let mut chars = mode.chars();
    let kind = chars.next().filter(|c| matches!(c, 'L' | 'S'))?;
    let rest = chars.as_str();
    let (spatial, rest) = rest.split_once('T')?;
    let temporal: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let (spatial, temporal) = (spatial.parse::<u8>().ok().filter(|n| *n >= 1)?, temporal.parse::<u8>().ok().filter(|n| *n >= 1)?);
    Some((kind, spatial, temporal))
}

/// The mid of a consumer: str0m keeps at most 16 characters of a mid and turns all but letters and
/// digits into `_`, so two other mids could become one. The node's are numbers.
fn consumer_mid(rtp: &Value) -> Result<String, Error> {
    rtp["mid"]
        .as_str()
        .filter(|mid| (1..=16).contains(&mid.len()) && mid.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_string)
        .ok_or_else(|| Error::invalid(format!("consumer has no usable mid: {}", rtp["mid"])))
}

/// One video consumer of the node as a `Sink`'s `rtp_parameters` describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VideoConsumer {
    pub mid: String,
    pub codec: RecvCodec,
    pub ssrc: u32,
    pub rtx_ssrc: u32,
    /// Spatial layers within each picture: the `L` of an SVC `scalabilityMode`, 1 without one and
    /// for simulcast (`S`), whose streams reach a consumer one at a time.
    pub spatial_layers: u8,
    /// The consumer's feedback has a plain `nack`: the node resends what is reported lost.
    pub nack: bool,
    /// The node takes key frame requests as PLI (`nack pli`); without it, as FIR (`ccm fir`) when
    /// the consumer lists that.
    pub pli: bool,
    pub fir: bool,
    /// `transport-cc`, with the extension listed: the node estimates its sending rate from the
    /// feedback.
    pub transport_cc: bool,
}

impl VideoConsumer {
    /// The consumer in `rtp`: a codec the session took from the router, on its payload type, with
    /// its RTX, and every extension str0m reads at the id the session was built with.
    pub fn from_rtp_parameters(rtp: &Value, audio: &RecvWire, video: &RecvVideoWire) -> Result<Self, Error> {
        let mid = consumer_mid(rtp)?;
        // A consumer forwards one codec, the first, and its RTX after it.
        let codecs = rtp["codecs"].as_array().filter(|c| !c.is_empty()).ok_or_else(|| Error::invalid("consumer has no codecs"))?;
        let entry = &codecs[0];
        let named = received_codec(entry).map_err(Error::InvalidParameters)?;
        let pt = entry["payloadType"]
            .as_u64()
            .filter(|pt| *pt < 128)
            .ok_or_else(|| Error::invalid("consumer has no usable payloadType"))? as u8;
        let taken = video.codec(pt).ok_or_else(|| Error::invalid(format!("consumer payload type {pt} is not a video codec the session took from the router")))?;
        // H264's profile is the router entry's, on its payload type: the consumer carries the
        // producer's own profile-level-id (a webcam's 42001f on the router's 420034 entry).
        let codec = match (named, taken.codec) {
            (RecvCodec::H264 | RecvCodec::H264High, RecvCodec::H264 | RecvCodec::H264High) => taken.codec,
            _ => named,
        };
        if taken.codec != codec {
            return Err(Error::invalid(format!("consumer payload type {pt} is {} at the router, not {}", taken.codec.name(), codec.name())));
        }
        let rtx = codecs
            .iter()
            .find(|c| is_mime(c, "video/rtx") && c["parameters"]["apt"].as_u64() == Some(u64::from(pt)))
            .ok_or_else(|| Error::invalid("consumer has no RTX"))?;
        if rtx["payloadType"].as_u64() != Some(u64::from(taken.rtx_pt)) {
            return Err(Error::invalid(format!("consumer RTX payload type {} is not the router's {}", rtx["payloadType"], taken.rtx_pt)));
        }
        let encoding = &rtp["encodings"][0];
        let ssrc_of = |value: &Value| value.as_u64().and_then(|ssrc| u32::try_from(ssrc).ok()).filter(|ssrc| *ssrc != 0);
        let ssrc = ssrc_of(&encoding["ssrc"]).ok_or_else(|| Error::invalid("consumer has no usable encodings[0].ssrc"))?;
        if encoding["rtx"].is_null() {
            return Err(Error::invalid("consumer has no RTX"));
        }
        let rtx_ssrc = ssrc_of(&encoding["rtx"]["ssrc"])
            .filter(|rtx| *rtx != ssrc)
            .ok_or_else(|| Error::invalid("consumer has no usable encodings[0].rtx.ssrc"))?;

        let spatial_layers = match encoding["scalabilityMode"].as_str() {
            None => 1,
            Some(mode) => match (scalability_mode(mode), codec) {
                (None, _) => return Err(Error::invalid(format!("consumer's scalabilityMode {mode:?} cannot be read"))),
                (Some((_, spatial, _)), RecvCodec::Av1) if spatial > 1 => return Err(Error::invalid("AV1 with spatial layers is not received here")),
                // An H26x consumer's L counts the sender's simulcast encodings (a webcam's L2T3), of
                // which the node forwards one at a time on the one SSRC: one layer in each picture.
                (Some(_), codec) if codec.is_h26x() => 1,
                (Some(('L', spatial, _)), _) => spatial,
                (Some(_), _) => 1,
            },
        };

        let ids = video.extensions.as_ref().map_err(|why| Error::invalid(format!("the router's video extension ids do not fit the session's: {why}")))?;
        let read = ids.with_audio(audio);
        let extensions = rtp["headerExtensions"]
            .as_array()
            .ok_or_else(|| Error::invalid("consumer has no headerExtensions"))?;
        let mut twcc_listed = false;
        for extension in extensions {
            let uri = extension["uri"].as_str().unwrap_or_default();
            let id = extension["id"].as_u64().ok_or_else(|| Error::invalid(format!("consumer extension {uri} has no usable id")))?;
            match read.iter().find(|(read_uri, _)| *read_uri == uri) {
                Some((_, session)) if session.map(u64::from) != Some(id) => {
                    return Err(Error::invalid(format!("consumer numbers {uri} {id}, the router {session:?}")));
                }
                Some(_) => twcc_listed |= uri == URI_TWCC,
                // An extension str0m does not read is skipped, unless it sits on the id of one it
                // reads: str0m would read it as that one.
                None if read.iter().any(|(_, session)| session.map(u64::from) == Some(id)) => {
                    return Err(Error::invalid(format!("consumer numbers {uri} {id}, an id the session reads as another extension")));
                }
                None => {}
            }
        }

        let feedback = entry["rtcpFeedback"].as_array().map(Vec::as_slice).unwrap_or_default();
        let has = |kind: &str, parameter: &str| feedback.iter().any(|f| f["type"] == kind && f["parameter"].as_str().unwrap_or_default() == parameter);
        Ok(VideoConsumer {
            mid,
            codec,
            ssrc,
            rtx_ssrc,
            spatial_layers,
            nack: has("nack", ""),
            pli: has("nack", "pli"),
            fir: has("ccm", "fir"),
            transport_cc: has("transport-cc", "") && twcc_listed,
        })
    }
}

/// One Opus consumer of the node as a `Sink`'s `rtp_parameters` describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AudioConsumer {
    pub mid: String,
    pub ssrc: u32,
    /// The consumer's Opus feedback has a plain `nack`: the node resends what is reported lost.
    pub nack: bool,
    /// The consumer's Opus feedback has `transport-cc` and its packets carry the transport-wide
    /// sequence number: the node estimates its sending rate from the feedback.
    pub transport_cc: bool,
    /// The consumer lists the audio level extension: its packets carry the sender's level.
    pub audio_level: bool,
}

impl AudioConsumer {
    /// The consumer in `rtp`, which must be Opus on the router's payload type with every
    /// extension str0m reads at the id the session was built with.
    pub fn from_rtp_parameters(rtp: &Value, wire: &RecvWire) -> Result<Self, Error> {
        let mid = consumer_mid(rtp)?;
        // A consumer forwards one codec, the first; Opus has no RTX after it.
        let codec = rtp["codecs"].get(0).ok_or_else(|| Error::invalid("consumer has no codecs"))?;
        if !(is_mime(codec, "audio/opus") && codec["clockRate"].as_u64() == Some(48_000) && codec["channels"].as_u64() == Some(2)) {
            return Err(Error::invalid(format!("consumer is not 48 kHz stereo Opus: {}", codec["mimeType"])));
        }
        let pt = codec["payloadType"]
            .as_u64()
            .filter(|pt| *pt < 128)
            .ok_or_else(|| Error::invalid("consumer has no usable payloadType"))?;
        if pt != u64::from(wire.pt) {
            return Err(Error::invalid(format!("consumer payload type {pt} is not the router's Opus {}", wire.pt)));
        }
        let ssrc = rtp["encodings"][0]["ssrc"]
            .as_u64()
            .and_then(|ssrc| u32::try_from(ssrc).ok())
            .filter(|ssrc| *ssrc != 0)
            .ok_or_else(|| Error::invalid("consumer has no usable encodings[0].ssrc"))?;

        let extensions = rtp["headerExtensions"]
            .as_array()
            .ok_or_else(|| Error::invalid("consumer has no headerExtensions"))?;
        let (mut twcc_listed, mut audio_level) = (false, false);
        for extension in extensions {
            let uri = extension["uri"].as_str().unwrap_or_default();
            let id = extension["id"].as_u64().ok_or_else(|| Error::invalid(format!("consumer extension {uri} has no usable id")))?;
            let read = [(URI_MID, wire.mid_id), (URI_TWCC, wire.twcc_id), (URI_AUDIO_LEVEL, wire.audio_level_id)];
            match read.iter().find(|(read_uri, _)| *read_uri == uri) {
                Some((_, session)) if session.map(u64::from) != Some(id) => {
                    return Err(Error::invalid(format!("consumer numbers {uri} {id}, the router {session:?}")));
                }
                Some(_) => {
                    twcc_listed |= uri == URI_TWCC;
                    audio_level |= uri == URI_AUDIO_LEVEL;
                }
                // An extension str0m does not read is skipped, unless it sits on the id of one it
                // reads: str0m would read it as that one.
                None if read.iter().any(|(_, session)| session.map(u64::from) == Some(id)) => {
                    return Err(Error::invalid(format!("consumer numbers {uri} {id}, an id the session reads as another extension")));
                }
                None => {}
            }
        }

        let feedback = codec["rtcpFeedback"].as_array().map(Vec::as_slice).unwrap_or_default();
        let has = |kind: &str| feedback.iter().any(|f| f["type"] == kind && f["parameter"].as_str().is_none_or(str::is_empty));
        Ok(AudioConsumer { mid, ssrc, nack: has("nack"), transport_cc: has("transport-cc") && twcc_listed, audio_level })
    }
}

/// The parts of the node's transport parameters the engine uses.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RemoteTransport {
    pub ufrag: String,
    pub pass: String,
    /// The node's first UDP candidate.
    pub candidate: SocketAddr,
    /// The sha-256 fingerprint of the node's DTLS certificate.
    pub fingerprint: Vec<u8>,
}

impl RemoteTransport {
    pub fn from_json(transport: &Value) -> Result<Self, Error> {
        let ice = &transport["ice_parameters"];
        let text = |value: &Value, what: &str| {
            value
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| Error::invalid(format!("transport has no {what}")))
        };
        let ufrag = text(&ice["usernameFragment"], "ice_parameters.usernameFragment")?;
        let pass = text(&ice["password"], "ice_parameters.password")?;

        let candidates = transport["ice_candidates"]
            .as_array()
            .ok_or_else(|| Error::invalid("transport has no ice_candidates"))?;
        let udp = candidates
            .iter()
            .find(|c| c["protocol"] == "udp")
            .ok_or_else(|| Error::invalid("transport has no UDP candidate"))?;
        let ip: IpAddr = udp["address"]
            .as_str()
            .and_then(|a| a.parse().ok())
            .ok_or_else(|| Error::invalid("UDP candidate has no usable address"))?;
        let port = udp["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .ok_or_else(|| Error::invalid("UDP candidate has no usable port"))?;

        let fingerprint = transport["dtls_parameters"]["fingerprints"]
            .as_array()
            .ok_or_else(|| Error::invalid("transport has no dtls_parameters.fingerprints"))?
            .iter()
            .find(|f| f["algorithm"] == "sha-256")
            .and_then(|f| f["value"].as_str())
            .ok_or_else(|| Error::invalid("transport has no sha-256 fingerprint"))?;
        let fingerprint = parse_fingerprint(fingerprint)
            .ok_or_else(|| Error::invalid("sha-256 fingerprint is not 32 hex bytes"))?;

        Ok(RemoteTransport {
            ufrag,
            pass,
            candidate: SocketAddr::new(ip, port),
            fingerprint,
        })
    }
}

fn parse_fingerprint(value: &str) -> Option<Vec<u8>> {
    let bytes = value
        .split(':')
        .map(|b| (b.len() == 2).then(|| u8::from_str_radix(b, 16).ok()).flatten())
        .collect::<Option<Vec<u8>>>()?;
    (bytes.len() == 32).then_some(bytes)
}

/// The engine's DTLS parameters as a client sends them in `ConnectTransport`.
pub(crate) fn dtls_parameters(hash_func: &str, bytes: &[u8]) -> Value {
    let value = bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    json!({
        "role": "client",
        "fingerprints": [ { "algorithm": hash_func, "value": value } ],
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn caps() -> Value {
        serde_json::from_str(include_str!("../testdata/router_rtp_capabilities.json")).unwrap()
    }

    fn transport() -> Value {
        serde_json::from_str(include_str!("../testdata/transport.json")).unwrap()
    }

    /// The capabilities of the probe's node (mediasoup 0.33.1) with AV1 as the backend declares it
    /// and before H264, as the backend has them: AV1 at 100, H264 at 102.
    fn caps_av1() -> Value {
        serde_json::from_str(include_str!("../testdata/router_rtp_capabilities_av1.json")).unwrap()
    }

    #[test]
    fn wire_from_real_capabilities() {
        let wire = Wire::from_router_capabilities(&caps(), VideoCodec::H264).unwrap();
        assert_eq!((wire.pt, wire.rtx_pt), (100, 101));
        assert_eq!((wire.mid_id, wire.abs_send_time_id, wire.twcc_id), (1, 4, 5));
        assert_eq!(wire.format, Format::H264 { profile_level_id: 0x420034 });

        let rtp = wire.rtp_parameters(MID, 7, 8, "cname");
        assert_eq!(rtp["mid"], "0");
        assert_eq!(rtp["codecs"][0]["mimeType"], "video/H264");
        assert_eq!(rtp["codecs"][0]["payloadType"], 100);
        assert_eq!(rtp["codecs"][0]["parameters"]["packetization-mode"], 1);
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], 100);
        assert_eq!(rtp["encodings"][0]["ssrc"], 7);
        assert_eq!(rtp["encodings"][0]["rtx"]["ssrc"], 8);
        assert_eq!(rtp["rtcp"]["cname"], "cname");
        // H264 signals what it did before AV1: three extensions.
        let uris: Vec<&str> = rtp["headerExtensions"].as_array().unwrap().iter().map(|e| e["uri"].as_str().unwrap()).collect();
        assert_eq!(uris, vec![URI_MID, URI_ABS_SEND_TIME, URI_TWCC]);
        // A router without AV1 has none to give.
        assert!(Wire::from_router_capabilities(&caps(), VideoCodec::Av1).is_err());
    }

    #[test]
    fn wire_with_av1() {
        let caps = caps_av1();
        let av1 = Wire::from_router_capabilities(&caps, VideoCodec::Av1).unwrap();
        let h264 = Wire::from_router_capabilities(&caps, VideoCodec::H264).unwrap();
        // Each codec with its own RTX, whatever the order of the router's list.
        let pt_of = |mime: &str| caps["codecs"].as_array().unwrap().iter().find(|c| c["mimeType"] == mime).unwrap()["preferredPayloadType"].as_u64().unwrap() as u8;
        let rtx_of = |pt: u8| {
            caps["codecs"].as_array().unwrap().iter().find(|c| c["mimeType"] == "video/rtx" && c["parameters"]["apt"] == pt).unwrap()["preferredPayloadType"].as_u64().unwrap() as u8
        };
        assert_eq!((av1.pt, av1.rtx_pt), (pt_of("video/AV1"), rtx_of(pt_of("video/AV1"))));
        assert_eq!((h264.pt, h264.rtx_pt), (pt_of("video/H264"), rtx_of(pt_of("video/H264"))));
        assert_ne!(av1.pt, h264.pt);
        assert_eq!(av1.format, Format::Av1 { profile: 0, level_idx: 13, tier: 0, dependency_descriptor_id: 7 });
        assert!(matches!(h264.format, Format::H264 { profile_level_id: 0x420034 }));

        let rtp = av1.rtp_parameters(MID, 7, 8, "cname");
        assert_eq!(rtp["codecs"][0]["mimeType"], "video/AV1");
        assert_eq!(rtp["codecs"][0]["payloadType"], av1.pt);
        assert_eq!(rtp["codecs"][0]["clockRate"], 90000);
        assert_eq!(rtp["codecs"][0]["parameters"], json!({ "profile": 0, "level-idx": 13, "tier": 0 }));
        assert_eq!(rtp["codecs"][1]["mimeType"], "video/rtx");
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], av1.pt);
        let ext = rtp["headerExtensions"].as_array().unwrap();
        assert_eq!(ext.len(), 4);
        assert_eq!(ext[3], json!({ "uri": DEPENDENCY_DESCRIPTOR_URI, "id": 7, "encrypt": false, "parameters": {} }));
        let h264_ext = h264.rtp_parameters(MID, 7, 8, "cname")["headerExtensions"].as_array().unwrap().len();
        assert_eq!(h264_ext, 3);

        // AV1 needs the Dependency Descriptor from the router.
        let mut no_dd = caps.clone();
        no_dd["headerExtensions"].as_array_mut().unwrap().retain(|e| e["uri"] != DEPENDENCY_DESCRIPTOR_URI);
        assert!(Wire::from_router_capabilities(&no_dd, VideoCodec::Av1).is_err());
        assert!(Wire::from_router_capabilities(&no_dd, VideoCodec::H264).is_ok());
        // Absent parameters are what the format infers, unusable ones are errors.
        let mut bare = caps.clone();
        let entry = bare["codecs"].as_array_mut().unwrap().iter_mut().find(|c| c["mimeType"] == "video/AV1").unwrap();
        entry["parameters"] = json!({ "level-idx": "8" });
        let wire = Wire::from_router_capabilities(&bare, VideoCodec::Av1).unwrap();
        assert_eq!(wire.format, Format::Av1 { profile: 0, level_idx: 8, tier: 0, dependency_descriptor_id: 7 });
        entry_set(&mut bare, json!({ "profile": 300 }));
        assert!(Wire::from_router_capabilities(&bare, VideoCodec::Av1).is_err());
        entry_set(&mut bare, json!({ "tier": "high" }));
        assert!(Wire::from_router_capabilities(&bare, VideoCodec::Av1).is_err());
        let mut no_rtx = caps.clone();
        no_rtx["codecs"].as_array_mut().unwrap().retain(|c| !(c["mimeType"] == "video/rtx" && c["parameters"]["apt"] == av1.pt));
        assert!(Wire::from_router_capabilities(&no_rtx, VideoCodec::Av1).is_err());
    }

    /// `caps()` with its H264 entry and RTX replaced by one pair for each `(profile-level-id, payload
    /// type)` in the order given, the RTX at the payload type after it.
    fn caps_h264(entries: &[(&str, u8)]) -> Value {
        let mut caps = caps();
        let (h264, rtx) = (caps["codecs"][0].clone(), caps["codecs"][1].clone());
        let mut codecs = Vec::new();
        for &(profile_level_id, pt) in entries {
            let mut entry = h264.clone();
            entry["parameters"]["profile-level-id"] = json!(profile_level_id);
            entry["preferredPayloadType"] = json!(pt);
            let mut retransmission = rtx.clone();
            retransmission["parameters"]["apt"] = json!(pt);
            retransmission["preferredPayloadType"] = json!(pt + 1);
            codecs.extend([entry, retransmission]);
        }
        caps["codecs"] = json!(codecs);
        caps
    }

    /// The node's two H264 entries at the payload types mediasoup gives them after Opus, AV1 and VP9.
    const BASELINE: (&str, u8) = ("420034", 105);
    const HIGH: (&str, u8) = ("640034", 107);
    const CONSTRAINED_HIGH: (&str, u8) = ("640c34", 107);

    #[test]
    fn h264_and_h264_high_take_their_own_router_entries() {
        let pick = |caps: &Value, codec| Wire::from_router_capabilities(caps, codec).map(|w| (w.codec, w.pt, w.rtx_pt, w.format));
        let baseline = Ok((VideoCodec::H264, 105, 106, Format::H264 { profile_level_id: 0x420034 }));
        let high = Ok((VideoCodec::H264High, 107, 108, Format::H264 { profile_level_id: 0x640034 }));
        // The node's order, and reversed: the order does not decide.
        for caps in [caps_h264(&[BASELINE, HIGH]), caps_h264(&[HIGH, BASELINE])] {
            assert_eq!(pick(&caps, VideoCodec::H264), baseline);
            assert_eq!(pick(&caps, VideoCodec::H264High), high);
        }

        // The RTP parameters carry the chosen entry's own parameters.
        let wire = Wire::from_router_capabilities(&caps_h264(&[BASELINE, HIGH]), VideoCodec::H264High).unwrap();
        let rtp = wire.rtp_parameters(MID, 7, 8, "cname");
        assert_eq!(rtp["codecs"][0]["mimeType"], "video/H264");
        assert_eq!(rtp["codecs"][0]["payloadType"], 107);
        assert_eq!(rtp["codecs"][0]["parameters"]["profile-level-id"], "640034");
        assert_eq!(rtp["codecs"][0]["parameters"]["packetization-mode"], 1);
        assert_eq!(rtp["codecs"][1]["payloadType"], 108);
        assert_eq!(rtp["codecs"][1]["parameters"]["apt"], 107);
        assert_eq!(rtp["headerExtensions"].as_array().unwrap().len(), 3);
        let wire = Wire::from_router_capabilities(&caps_h264(&[HIGH, BASELINE]), VideoCodec::H264).unwrap();
        assert_eq!(wire.rtp_parameters(MID, 7, 8, "cname")["codecs"][0]["parameters"]["profile-level-id"], "420034");

        // Only Baseline: no High to send.
        let only_baseline = caps_h264(&[BASELINE]);
        assert_eq!(pick(&only_baseline, VideoCodec::H264), baseline);
        let error = Wire::from_router_capabilities(&only_baseline, VideoCodec::H264High).unwrap_err();
        assert!(error.to_string().contains("router has no H264High"), "{error}");
        // The router before High, as the test data has it.
        assert!(Wire::from_router_capabilities(&caps(), VideoCodec::H264High).is_err());
        assert!(Wire::from_router_capabilities(&caps_av1(), VideoCodec::H264High).is_err());

        // Only High: H264 never lands on it.
        let only_high = caps_h264(&[HIGH]);
        assert_eq!(pick(&only_high, VideoCodec::H264High), high);
        let error = Wire::from_router_capabilities(&only_high, VideoCodec::H264).unwrap_err();
        assert!(error.to_string().contains("router has no H264"), "{error}");

        // Constrained High is not High.
        for caps in [caps_h264(&[BASELINE, CONSTRAINED_HIGH]), caps_h264(&[CONSTRAINED_HIGH])] {
            assert!(Wire::from_router_capabilities(&caps, VideoCodec::H264High).is_err());
        }
        assert_eq!(pick(&caps_h264(&[BASELINE, CONSTRAINED_HIGH]), VideoCodec::H264), baseline);

        // High's RTX is its own, not Baseline's.
        let mut no_high_rtx = caps_h264(&[BASELINE, HIGH]);
        no_high_rtx["codecs"].as_array_mut().unwrap().retain(|c| c["parameters"]["apt"] != 107);
        assert!(Wire::from_router_capabilities(&no_high_rtx, VideoCodec::H264High).is_err());
        assert_eq!(pick(&no_high_rtx, VideoCodec::H264), baseline);
    }

    fn entry_set(caps: &mut Value, parameters: Value) {
        let entry = caps["codecs"].as_array_mut().unwrap().iter_mut().find(|c| c["mimeType"] == "video/AV1").unwrap();
        entry["parameters"] = parameters;
    }

    #[test]
    fn wire_errors_without_panicking() {
        assert!(Wire::from_router_capabilities(&json!({}), VideoCodec::H264).is_err());
        assert!(Wire::from_router_capabilities(&json!(null), VideoCodec::H264).is_err());
        assert!(Wire::from_router_capabilities(&json!(null), VideoCodec::Av1).is_err());

        let mut no_rtx = caps();
        no_rtx["codecs"].as_array_mut().unwrap().retain(|c| c["mimeType"] != "video/rtx");
        assert!(Wire::from_router_capabilities(&no_rtx, VideoCodec::H264).is_err());

        let mut no_twcc = caps();
        no_twcc["headerExtensions"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["uri"] != URI_TWCC);
        assert!(Wire::from_router_capabilities(&no_twcc, VideoCodec::H264).is_err());

        let mut bad_pt = caps();
        bad_pt["codecs"][0]["preferredPayloadType"] = json!(300);
        assert!(Wire::from_router_capabilities(&bad_pt, VideoCodec::H264).is_err());
    }

    /// `caps` with the Opus entry the node's router makes from its config (stereo, FEC, DTX,
    /// 128 kbit/s) and mediasoup's feedback for it, at payload type 111.
    pub(crate) fn with_opus(mut caps: Value) -> Value {
        caps["codecs"].as_array_mut().unwrap().push(json!({
            "kind": "audio",
            "mimeType": "audio/opus",
            "preferredPayloadType": 111,
            "clockRate": 48000,
            "channels": 2,
            "parameters": { "stereo": 1, "useinbandfec": 1, "usedtx": 1, "maxaveragebitrate": 128000, "maxplaybackrate": 48000 },
            "rtcpFeedback": [ { "type": "nack", "parameter": "" }, { "type": "transport-cc", "parameter": "" } ],
        }));
        caps
    }

    #[test]
    fn audio_wire_from_the_routers_opus() {
        let audio = AudioWire::from_router_capabilities(&with_opus(caps()), 128_000, 20).unwrap();
        assert_eq!(audio.pt, 111);
        // The router lists abs-send-time for video only.
        assert_eq!((audio.mid_id, audio.abs_send_time_id, audio.twcc_id), (Some(1), None, Some(5)));
        let video = Wire::from_router_capabilities(&caps(), VideoCodec::H264).unwrap();
        assert!(audio.check_extensions(&video).is_ok());

        let rtp = audio.rtp_parameters(2_941_830_211, "the session's cname");
        assert_eq!(
            rtp,
            json!({
                "mid": "a0",
                "codecs": [{
                    "mimeType": "audio/opus",
                    "payloadType": 111,
                    "clockRate": 48000,
                    "channels": 2,
                    "parameters": {
                        "stereo": 1,
                        "sprop-stereo": 1,
                        "useinbandfec": 1,
                        "usedtx": 0,
                        "maxaveragebitrate": 128000,
                        "maxplaybackrate": 48000,
                        "ptime": 20,
                    },
                    // No NACK: nothing could answer one.
                    "rtcpFeedback": [ { "type": "transport-cc", "parameter": "" } ],
                }],
                "headerExtensions": [
                    { "uri": URI_MID, "id": 1, "encrypt": false, "parameters": {} },
                    { "uri": URI_TWCC, "id": 5, "encrypt": false, "parameters": {} },
                ],
                // No RTX.
                "encodings": [ { "ssrc": 2_941_830_211u32 } ],
                "rtcp": { "cname": "the session's cname", "reducedSize": true },
            })
        );
        let ten = AudioWire::from_router_capabilities(&with_opus(caps()), 64_000, 10).unwrap().rtp_parameters(1, "c");
        assert_eq!((ten["codecs"][0]["parameters"]["ptime"].as_u64(), ten["codecs"][0]["parameters"]["maxaveragebitrate"].as_u64()), (Some(10), Some(64_000)));
    }

    #[test]
    fn a_router_without_stereo_opus_or_numbering_audio_apart_has_no_audio() {
        let error = AudioWire::from_router_capabilities(&caps(), 128_000, 20).unwrap_err();
        assert!(error.to_string().contains("no 48 kHz stereo Opus"), "{error}");
        for (field, value) in [("channels", json!(1)), ("clockRate", json!(44100)), ("mimeType", json!("audio/PCMU")), ("preferredPayloadType", json!(300))] {
            let mut caps = with_opus(caps());
            caps["codecs"][2][field] = value;
            assert!(AudioWire::from_router_capabilities(&caps, 128_000, 20).is_err(), "{field}");
        }
        assert!(AudioWire::from_router_capabilities(&json!(null), 128_000, 20).is_err());

        // A router that numbers transport-cc for audio apart from video's.
        let video = Wire::from_router_capabilities(&caps(), VideoCodec::H264).unwrap();
        let mut apart = with_opus(caps());
        for e in apart["headerExtensions"].as_array_mut().unwrap() {
            if e["uri"] == URI_TWCC && e["kind"] == "audio" {
                e["preferredId"] = json!(12);
            }
        }
        let audio = AudioWire::from_router_capabilities(&apart, 128_000, 20).unwrap();
        assert_eq!(audio.twcc_id, Some(12));
        assert!(audio.check_extensions(&video).unwrap_err().to_string().contains(URI_TWCC));
        // A router that gives another audio extension the id of video's mid, abs-send-time or
        // transport-cc: str0m would write those under it on every audio packet.
        for taken in [1, 4, 5] {
            let mut shared = with_opus(caps());
            for e in shared["headerExtensions"].as_array_mut().unwrap() {
                if e["uri"] == "urn:ietf:params:rtp-hdrext:ssrc-audio-level" {
                    e["preferredId"] = json!(taken);
                }
            }
            let audio = AudioWire::from_router_capabilities(&shared, 128_000, 20).unwrap();
            let error = audio.check_extensions(&video).unwrap_err().to_string();
            assert!(error.contains("ssrc-audio-level") && error.contains(&format!(" {taken} ")), "{error}");
        }
        // One that lists none for audio: nothing signalled, nothing to disagree with.
        let mut none = with_opus(caps());
        none["headerExtensions"].as_array_mut().unwrap().retain(|e| e["kind"] != "audio");
        let audio = AudioWire::from_router_capabilities(&none, 128_000, 20).unwrap();
        assert!(audio.check_extensions(&video).is_ok());
        assert_eq!(audio.rtp_parameters(1, "c")["headerExtensions"], json!([]));
    }

    #[test]
    fn transport_as_the_node_sends_it() {
        let remote = RemoteTransport::from_json(&transport()).unwrap();
        assert_eq!(remote.ufrag, "kef0zoir3oudxfrpr4zod2sdjjvo93ti");
        assert_eq!(remote.pass, "en8zibszzjtbk4burerkc9lavhec19l5");
        assert_eq!(remote.candidate, "127.0.0.1:39627".parse().unwrap());
        assert_eq!(remote.fingerprint.len(), 32);
        assert_eq!(remote.fingerprint[..3], [0xDB, 0x0D, 0x4E]);
    }

    #[test]
    fn tcp_candidates_are_skipped() {
        let mut t = transport();
        let udp = t["ice_candidates"][0].clone();
        let mut tcp = udp.clone();
        tcp["protocol"] = json!("tcp");
        tcp["port"] = json!(4443);
        t["ice_candidates"] = json!([tcp, udp]);
        assert_eq!(RemoteTransport::from_json(&t).unwrap().candidate.port(), 39627);

        t["ice_candidates"] = json!([tcp]);
        assert!(RemoteTransport::from_json(&t).is_err());
    }

    #[test]
    fn bad_transports_are_errors() {
        let base = transport();
        let mut cases = Vec::new();
        for (path, value) in [
            ("/ice_parameters/password", json!(null)),
            ("/ice_parameters/usernameFragment", json!(5)),
            ("/ice_candidates", json!("none")),
            ("/ice_candidates/0/address", json!("not an ip")),
            ("/ice_candidates/0/port", json!(70000)),
            ("/dtls_parameters/fingerprints/2/value", json!("DB:0D")),
            ("/dtls_parameters/fingerprints/2/value", json!("zz:".repeat(31) + "zz")),
            ("/dtls_parameters/fingerprints/2/algorithm", json!("sha-999")),
        ] {
            let mut t = base.clone();
            *t.pointer_mut(path).unwrap() = value;
            cases.push(t);
        }
        cases.push(json!({}));
        cases.push(json!([1, 2, 3]));
        for case in cases {
            assert!(RemoteTransport::from_json(&case).is_err(), "{case}");
        }
    }

    #[test]
    fn dtls_parameters_shape() {
        let p = dtls_parameters("sha-256", &[0xAB, 0x01]);
        assert_eq!(p, json!({ "role": "client", "fingerprints": [ { "algorithm": "sha-256", "value": "AB:01" } ] }));
    }

    /// The router of the probe's node (mediasoup 0.33.2, Opus first as the node declares it, so at
    /// payload type 100), as a client gets it.
    pub(crate) fn caps_opus() -> Value {
        serde_json::from_str(include_str!("../testdata/router_rtp_capabilities_opus.json")).unwrap()
    }

    /// A consumer of the engine's stream audio on that router, as mediasoup describes it in the
    /// node's `Sink` (the probe's `receive` mode printed it), with `mid` and `ssrc`.
    pub(crate) fn opus_consumer(mid: &str, ssrc: u32) -> Value {
        let mut consumer: Value = serde_json::from_str(include_str!("../testdata/consumer_opus.json")).unwrap();
        consumer["mid"] = json!(mid);
        consumer["encodings"][0]["ssrc"] = json!(ssrc);
        consumer
    }

    #[test]
    fn an_opus_consumer_as_the_node_describes_it() {
        let wire = RecvWire::from_router_capabilities(&caps_opus()).unwrap();
        assert_eq!(wire, RecvWire { pt: 100, mid_id: Some(1), twcc_id: Some(5), audio_level_id: Some(6) });
        let consumer = AudioConsumer::from_rtp_parameters(&opus_consumer("3", 3_000_000_001), &wire).unwrap();
        assert_eq!(consumer, AudioConsumer { mid: "3".into(), ssrc: 3_000_000_001, nack: false, transport_cc: true, audio_level: true });

        // The feedback decides NACK and transport-cc, with the extension for the latter.
        let with_feedback = |feedback: Value| {
            let mut rtp = opus_consumer("0", 7);
            rtp["codecs"][0]["rtcpFeedback"] = feedback;
            AudioConsumer::from_rtp_parameters(&rtp, &wire).map(|c| (c.nack, c.transport_cc))
        };
        assert_eq!(with_feedback(json!([{ "type": "nack", "parameter": "" }, { "type": "transport-cc", "parameter": "" }])), Ok((true, true)));
        assert_eq!(with_feedback(json!([{ "type": "nack" }])), Ok((true, false)));
        // A key frame request is not a NACK.
        assert_eq!(with_feedback(json!([{ "type": "nack", "parameter": "pli" }])), Ok((false, false)));
        assert_eq!(with_feedback(json!([])), Ok((false, false)));
        assert_eq!(with_feedback(Value::Null), Ok((false, false)));
        let mut no_twcc = opus_consumer("0", 7);
        no_twcc["headerExtensions"].as_array_mut().unwrap().retain(|e| e["uri"] != URI_TWCC);
        assert_eq!(AudioConsumer::from_rtp_parameters(&no_twcc, &wire).map(|c| c.transport_cc), Ok(false));
        // Without the audio level extension its packets carry no level.
        let mut no_level = opus_consumer("0", 7);
        no_level["headerExtensions"].as_array_mut().unwrap().retain(|e| e["uri"] != URI_AUDIO_LEVEL);
        assert_eq!(AudioConsumer::from_rtp_parameters(&no_level, &wire).map(|c| (c.transport_cc, c.audio_level)), Ok((true, false)));
        // A router that lists none of the three for audio: a consumer without them.
        let bare = RecvWire { pt: 100, mid_id: None, twcc_id: None, audio_level_id: None };
        let mut none = opus_consumer("0", 7);
        none["headerExtensions"].as_array_mut().unwrap().retain(|e| ![URI_TWCC, URI_MID, URI_AUDIO_LEVEL].iter().any(|uri| e["uri"] == *uri));
        assert_eq!(AudioConsumer::from_rtp_parameters(&none, &bare).map(|c| (c.transport_cc, c.audio_level)), Ok((false, false)));
    }

    #[test]
    fn consumers_the_session_cannot_receive_are_refused() {
        let wire = RecvWire::from_router_capabilities(&caps_opus()).unwrap();
        let refused = |change: &dyn Fn(&mut Value), why: &str| {
            let mut rtp = opus_consumer("0", 7);
            change(&mut rtp);
            let error = AudioConsumer::from_rtp_parameters(&rtp, &wire).unwrap_err().to_string();
            assert!(error.contains(why), "{why}: {error}");
        };
        refused(&|rtp| rtp["mid"] = Value::Null, "mid");
        refused(&|rtp| rtp["mid"] = json!(""), "mid");
        // Two mids str0m would take as one.
        refused(&|rtp| rtp["mid"] = json!("a-b"), "mid");
        refused(&|rtp| rtp["mid"] = json!("12345678901234567"), "mid");
        refused(&|rtp| rtp["codecs"] = json!([]), "no codecs");
        refused(&|rtp| rtp["codecs"][0]["mimeType"] = json!("video/H264"), "not 48 kHz stereo Opus");
        refused(&|rtp| rtp["codecs"][0]["channels"] = json!(1), "not 48 kHz stereo Opus");
        refused(&|rtp| rtp["codecs"][0]["clockRate"] = json!(16000), "not 48 kHz stereo Opus");
        // str0m knows only the router's payload type, from before the consumer.
        refused(&|rtp| rtp["codecs"][0]["payloadType"] = json!(111), "is not the router's Opus 100");
        refused(&|rtp| rtp["codecs"][0]["payloadType"] = json!(200), "payloadType");
        refused(&|rtp| rtp["encodings"] = json!([]), "ssrc");
        refused(&|rtp| rtp["encodings"][0]["ssrc"] = json!(0), "ssrc");
        refused(&|rtp| rtp["encodings"][0]["ssrc"] = json!(1u64 << 32), "ssrc");
        refused(&|rtp| rtp["headerExtensions"] = Value::Null, "headerExtensions");
        // An extension str0m reads at another id than the router's, or another on one of its ids.
        let renumber = |uri: &'static str, id: u64| {
            move |rtp: &mut Value| {
                for e in rtp["headerExtensions"].as_array_mut().unwrap() {
                    if e["uri"] == uri {
                        e["id"] = json!(id);
                    }
                }
            }
        };
        refused(&renumber(URI_TWCC, 12), URI_TWCC);
        refused(&renumber(URI_MID, 3), URI_MID);
        refused(&renumber(URI_AUDIO_LEVEL, 7), URI_AUDIO_LEVEL);
        refused(&renumber("http://www.webrtc.org/experiments/rtp-hdrext/playout-delay", 6), "reads as another extension");
        refused(&|rtp| rtp["headerExtensions"][0]["id"] = json!("one"), "no usable id");
        assert!(AudioConsumer::from_rtp_parameters(&json!(null), &wire).is_err());
        // A router without Opus has nothing to receive.
        assert!(RecvWire::from_router_capabilities(&caps()).is_err());
    }

    /// A router entry of mediasoup's shape, with its feedback.
    fn video_entry(mime: &str, pt: u8, parameters: Value) -> Value {
        json!({
            "kind": "video", "mimeType": mime, "preferredPayloadType": pt, "clockRate": 90000, "parameters": parameters,
            "rtcpFeedback": [
                { "type": "nack", "parameter": "" }, { "type": "nack", "parameter": "pli" }, { "type": "ccm", "parameter": "fir" },
                { "type": "goog-remb", "parameter": "" }, { "type": "transport-cc", "parameter": "" },
            ],
        })
    }

    fn rtx_entry(pt: u8, apt: u8) -> Value {
        json!({ "kind": "video", "mimeType": "video/rtx", "preferredPayloadType": pt, "clockRate": 90000, "parameters": { "apt": apt }, "rtcpFeedback": [] })
    }

    /// The probe node's router (Opus 100, AV1 101, H264 Baseline 103) with the node's other video
    /// entries after it, each with its RTX at the next payload type: H264 High at 105, VP9 at 107,
    /// VP8 at 109.
    pub(crate) fn caps_video() -> Value {
        let mut caps = caps_opus();
        let codecs = caps["codecs"].as_array_mut().unwrap();
        codecs.extend([
            video_entry("video/H264", 105, json!({ "level-asymmetry-allowed": 1, "packetization-mode": 1, "profile-level-id": "640034" })),
            rtx_entry(106, 105),
            video_entry("video/VP9", 107, json!({ "profile-id": 0 })),
            rtx_entry(108, 107),
            video_entry("video/VP8", 109, json!({})),
            rtx_entry(110, 109),
        ]);
        caps
    }

    /// A consumer of the router of `caps_video` as mediasoup describes one in the node's `Sink`:
    /// the codec on payload type `pt` (its parameters as the router has them) and its RTX, `mid`,
    /// `ssrc` and `rtx_ssrc`, the router's video extensions.
    pub(crate) fn video_consumer(pt: u8, mid: &str, ssrc: u32, rtx_ssrc: u32) -> Value {
        let caps = caps_video();
        let codecs = caps["codecs"].as_array().unwrap();
        let entry = codecs.iter().find(|c| c["preferredPayloadType"] == pt).unwrap();
        let rtx = codecs.iter().find(|c| c["mimeType"] == "video/rtx" && c["parameters"]["apt"] == pt).unwrap();
        let codec = |c: &Value| json!({ "mimeType": c["mimeType"], "payloadType": c["preferredPayloadType"], "clockRate": 90000, "parameters": c["parameters"], "rtcpFeedback": c["rtcpFeedback"] });
        let ext = |uri: &str, id: u8| json!({ "uri": uri, "id": id, "encrypt": false, "parameters": {} });
        json!({
            "mid": mid,
            "codecs": [codec(entry), codec(rtx)],
            "headerExtensions": [
                ext(URI_MID, 1), ext(URI_ABS_SEND_TIME, 4), ext(URI_TWCC, 5), ext("urn:3gpp:video-orientation", 8),
                ext("http://www.webrtc.org/experiments/rtp-hdrext/playout-delay", 10),
            ],
            "encodings": [{ "ssrc": ssrc, "rtx": { "ssrc": rtx_ssrc } }],
            "rtcp": { "cname": "bRgasPfV4GdznpoytT0z", "reducedSize": true, "mux": true },
        })
    }

    fn video_wire(caps: &Value) -> (RecvWire, RecvVideoWire) {
        let audio = RecvWire::from_router_capabilities(caps).unwrap();
        let video = RecvVideoWire::from_router_capabilities(caps, &audio);
        (audio, video)
    }

    #[test]
    fn the_routers_video_entries_with_their_rtx_are_taken() {
        let (_, video) = video_wire(&caps_video());
        let taken: Vec<(RecvCodec, u8, u8)> = video.codecs.iter().map(|c| (c.codec, c.pt, c.rtx_pt)).collect();
        // VP8 is not received.
        assert_eq!(taken, vec![(RecvCodec::Av1, 101, 102), (RecvCodec::H264, 103, 104), (RecvCodec::H264High, 105, 106), (RecvCodec::Vp9, 107, 108)]);
        assert_eq!(video.codec(101).unwrap().format, RecvFormat::Av1 { profile: 0, level_idx: 13, tier: 0 });
        assert_eq!(video.codec(105).unwrap().format, RecvFormat::H264 { profile_level_id: 0x640034 });
        assert_eq!(video.codec(107).unwrap().format, RecvFormat::Vp9);
        assert_eq!(video.extensions, Ok(VideoExtensionIds { mid_id: Some(1), twcc_id: Some(5), abs_send_time_id: Some(4), dependency_descriptor_id: Some(7) }));

        // An entry without its RTX, one in packetization mode 0, a VP9 of profile 2: not taken.
        let mut caps = caps_video();
        let codecs = caps["codecs"].as_array_mut().unwrap();
        codecs.retain(|c| c["parameters"]["apt"] != 105);
        codecs.iter_mut().find(|c| c["preferredPayloadType"] == 103).unwrap()["parameters"]["packetization-mode"] = json!(0);
        codecs.iter_mut().find(|c| c["preferredPayloadType"] == 107).unwrap()["parameters"]["profile-id"] = json!("2");
        let (_, video) = video_wire(&caps);
        assert_eq!(video.codecs.iter().map(|c| c.codec).collect::<Vec<_>>(), vec![RecvCodec::Av1]);
        // A router without video takes none, and that is no error.
        let (_, video) = video_wire(&caps_opus_only());
        assert!(video.codecs.is_empty());
    }

    fn caps_opus_only() -> Value {
        let mut caps = caps_opus();
        caps["codecs"].as_array_mut().unwrap().retain(|c| c["kind"] == "audio");
        caps
    }

    #[test]
    fn a_router_whose_audio_and_video_ids_clash_takes_no_video_extensions() {
        let renumber = |uri: &str, kind: &str, id: u8| {
            let mut caps = caps_video();
            for e in caps["headerExtensions"].as_array_mut().unwrap() {
                if e["uri"] == uri && e["kind"] == kind {
                    e["preferredId"] = json!(id);
                }
            }
            video_wire(&caps).1.extensions
        };
        // The mid numbered apart for video.
        assert!(renumber(URI_MID, "video", 3).unwrap_err().contains(URI_MID));
        // abs-send-time on the audio level's id, the Dependency Descriptor on the audio mid's.
        let error = renumber(URI_ABS_SEND_TIME, "video", 6).unwrap_err();
        assert!(error.contains("id 6") && error.contains(URI_AUDIO_LEVEL), "{error}");
        assert!(renumber(DEPENDENCY_DESCRIPTOR_URI, "video", 1).is_err());
        // Video-only extensions on ids audio does not read fit.
        assert!(renumber(URI_ABS_SEND_TIME, "video", 12).is_ok());
    }

    #[test]
    fn a_video_consumer_as_the_node_describes_it() {
        let (audio, video) = video_wire(&caps_video());
        let consumer = VideoConsumer::from_rtp_parameters(&video_consumer(103, "4", 2_000_000_001, 2_000_000_002), &audio, &video).unwrap();
        assert_eq!(
            consumer,
            VideoConsumer { mid: "4".into(), codec: RecvCodec::H264, ssrc: 2_000_000_001, rtx_ssrc: 2_000_000_002, spatial_layers: 1, nack: true, pli: true, fir: true, transport_cc: true }
        );
        let high = VideoConsumer::from_rtp_parameters(&video_consumer(105, "5", 7, 8), &audio, &video).unwrap();
        assert_eq!(high.codec, RecvCodec::H264High);
        // A webcam's simulcast reaches the consumer one stream at a time, whichever way its mode
        // counts the encodings.
        for mode in ["S2T1", "L2T3", "L3T3_KEY"] {
            let mut simulcast = video_consumer(103, "4", 7, 8);
            simulcast["encodings"][0]["scalabilityMode"] = json!(mode);
            assert_eq!(VideoConsumer::from_rtp_parameters(&simulcast, &audio, &video).unwrap().spatial_layers, 1, "{mode}");
        }
        // The H264 profile is the router entry's on the payload type, not the producer's.
        let mut producers = video_consumer(105, "5", 7, 8);
        producers["codecs"][0]["parameters"]["profile-level-id"] = json!("42001f");
        assert_eq!(VideoConsumer::from_rtp_parameters(&producers, &audio, &video).unwrap().codec, RecvCodec::H264High);
        // Feedback: only FIR, no NACK, no transport-cc extension.
        let mut sparse = video_consumer(103, "4", 7, 8);
        sparse["codecs"][0]["rtcpFeedback"] = json!([{ "type": "ccm", "parameter": "fir" }, { "type": "transport-cc", "parameter": "" }]);
        sparse["headerExtensions"].as_array_mut().unwrap().retain(|e| e["uri"] != URI_TWCC);
        let sparse = VideoConsumer::from_rtp_parameters(&sparse, &audio, &video).unwrap();
        assert_eq!((sparse.nack, sparse.pli, sparse.fir, sparse.transport_cc), (false, false, true, false));
    }

    #[test]
    fn scalability_modes_read_as_svc_or_simulcast() {
        assert_eq!(scalability_mode("L1T3"), Some(('L', 1, 3)));
        assert_eq!(scalability_mode("L3T3_KEY"), Some(('L', 3, 3)));
        assert_eq!(scalability_mode("L2T2h"), Some(('L', 2, 2)));
        assert_eq!(scalability_mode("S2T1"), Some(('S', 2, 1)));
        for unreadable in ["", "L", "T3", "X1T1", "L0T1", "L1T0", "LxT1", "L1"] {
            assert_eq!(scalability_mode(unreadable), None, "{unreadable}");
        }
    }

    #[test]
    fn video_consumers_the_session_cannot_receive_are_refused() {
        let (audio, video) = video_wire(&caps_video());
        let refused = |pt: u8, change: &dyn Fn(&mut Value), why: &str| {
            let mut rtp = video_consumer(pt, "4", 7, 8);
            change(&mut rtp);
            let error = VideoConsumer::from_rtp_parameters(&rtp, &audio, &video).unwrap_err().to_string();
            assert!(error.contains(why), "{why}: {error}");
        };
        let none = |_: &mut Value| {};
        refused(103, &|rtp| rtp["mid"] = json!("a-b"), "mid");
        refused(103, &|rtp| rtp["codecs"] = json!([]), "no codecs");
        refused(109, &none, "VP8 is not received here");
        refused(103, &|rtp| rtp["codecs"][0]["mimeType"] = json!("video/H265"), "H265 is not received here");
        refused(103, &|rtp| rtp["codecs"][0]["mimeType"] = json!("video/theora"), "\"video/theora\" is not received here");
        refused(103, &|rtp| rtp["codecs"][0]["mimeType"] = json!("audio/opus"), "is not received here");
        refused(103, &|rtp| rtp["codecs"][0]["parameters"]["packetization-mode"] = json!(0), "packetization-mode 0 is not received here");
        refused(107, &|rtp| rtp["codecs"][0]["parameters"]["profile-id"] = json!(2), "VP9 profile 2 is not received here");
        refused(101, &|rtp| rtp["codecs"][0]["parameters"]["profile"] = json!(1), "AV1 profile 1 is not received here");
        // A payload type the session did not take, or that is another codec at the router.
        refused(103, &|rtp| rtp["codecs"][0]["payloadType"] = json!(99), "payload type 99 is not a video codec the session took");
        refused(103, &|rtp| rtp["codecs"][0]["payloadType"] = json!(107), "is VP9 at the router, not H264");
        refused(103, &|rtp| rtp["codecs"][0]["payloadType"] = json!(300), "payloadType");
        // No RTX, or another RTX.
        refused(103, &|rtp| rtp["codecs"].as_array_mut().unwrap().truncate(1), "no RTX");
        refused(103, &|rtp| rtp["encodings"][0].as_object_mut().unwrap().remove("rtx").map(drop).unwrap_or(()), "no RTX");
        refused(103, &|rtp| rtp["codecs"][1]["payloadType"] = json!(106), "RTX payload type 106 is not the router's 104");
        refused(103, &|rtp| rtp["encodings"][0]["rtx"]["ssrc"] = json!(7), "rtx.ssrc");
        refused(103, &|rtp| rtp["encodings"][0]["rtx"]["ssrc"] = json!(0), "rtx.ssrc");
        refused(103, &|rtp| rtp["encodings"][0]["ssrc"] = json!(0), "encodings[0].ssrc");
        // Spatial layers where none are received.
        refused(101, &|rtp| rtp["encodings"][0]["scalabilityMode"] = json!("L3T3_KEY"), "AV1 with spatial layers is not received here");
        refused(101, &|rtp| rtp["encodings"][0]["scalabilityMode"] = json!("S2T1"), "AV1 with spatial layers is not received here");
        refused(103, &|rtp| rtp["encodings"][0]["scalabilityMode"] = json!("Q1"), "scalabilityMode");
        // Extensions: one str0m reads at another id, another on an id it reads, none listed.
        let renumber = |uri: &'static str, id: u64| {
            move |rtp: &mut Value| {
                for e in rtp["headerExtensions"].as_array_mut().unwrap() {
                    if e["uri"] == uri {
                        e["id"] = json!(id);
                    }
                }
            }
        };
        refused(103, &renumber(URI_ABS_SEND_TIME, 12), URI_ABS_SEND_TIME);
        refused(103, &renumber("urn:3gpp:video-orientation", 6), "reads as another extension");
        refused(103, &|rtp| rtp["headerExtensions"] = Value::Null, "headerExtensions");
        // A router whose ids clash: every video sink.
        let mut clash = caps_video();
        for e in clash["headerExtensions"].as_array_mut().unwrap() {
            if e["uri"] == URI_MID && e["kind"] == "video" {
                e["preferredId"] = json!(3);
            }
        }
        let (audio, video) = video_wire(&clash);
        let error = VideoConsumer::from_rtp_parameters(&video_consumer(103, "4", 7, 8), &audio, &video).unwrap_err().to_string();
        assert!(error.contains("video extension ids do not fit"), "{error}");
    }

    fn node_fixture(name: &str) -> Value {
        let path = format!("{}/testdata/node/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn the_dev_nodes_router_and_sinks_as_it_sends_them() {
        // Captured from the dev node: its router, and the `Sink` answers of a Chromium sender's VP9
        // webcam (L3T3_KEY), H264 simulcast webcam (L2T3), H264 share and the share's sound.
        let caps = node_fixture("router_rtp_capabilities.json");
        let (audio, video) = video_wire(&caps);
        assert_eq!(audio, RecvWire { pt: 100, mid_id: Some(1), twcc_id: Some(5), audio_level_id: Some(6) });
        let taken: Vec<(RecvCodec, u8, u8)> = video.codecs.iter().map(|c| (c.codec, c.pt, c.rtx_pt)).collect();
        assert_eq!(taken, vec![(RecvCodec::Av1, 101, 102), (RecvCodec::Vp9, 103, 104), (RecvCodec::H264, 105, 106), (RecvCodec::H264High, 107, 108)]);
        assert_eq!(video.extensions, Ok(VideoExtensionIds { mid_id: Some(1), twcc_id: Some(5), abs_send_time_id: Some(4), dependency_descriptor_id: Some(7) }));

        let parsed = |name: &str| VideoConsumer::from_rtp_parameters(&node_fixture(name), &audio, &video).unwrap();
        let webcam = parsed("consumer_webcam_h264_simulcast.json");
        assert_eq!((webcam.codec, webcam.spatial_layers, webcam.ssrc, webcam.rtx_ssrc), (RecvCodec::H264, 1, 622_920_568, 622_920_569));
        assert!(webcam.nack && webcam.pli && webcam.fir && webcam.transport_cc);
        let share = parsed("consumer_stream_h264.json");
        assert_eq!((share.codec, share.spatial_layers, share.mid.as_str()), (RecvCodec::H264, 1, "0"));
        let vp9 = parsed("consumer_webcam_vp9.json");
        assert_eq!((vp9.codec, vp9.spatial_layers), (RecvCodec::Vp9, 3));
        for name in ["consumer_webcam_h264_simulcast.json", "consumer_stream_h264.json"] {
            assert_eq!(VideoConsumer::from_rtp_parameters(&node_fixture(name), &audio, &video).map(|c| c.codec), Ok(RecvCodec::H264), "{name}");
        }
        let sound = AudioConsumer::from_rtp_parameters(&node_fixture("consumer_stream_audio_opus.json"), &audio).unwrap();
        assert!(sound.transport_cc && sound.audio_level && !sound.nack, "{sound:?}");
    }
}
