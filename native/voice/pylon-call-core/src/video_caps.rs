// The video half of the receive capabilities this client states with `--watch`, one of two sets.
//
// Chromium's (`--capture-video`): what the app's Chromium states (mediasoup-client's
// `recvRtpCapabilities`, Chromium's own codec parameters on the router's payload types). The node
// intersects every member's codecs to choose what a sender sends, so a capture made by this client
// must not narrow or widen that set: it states the app's whole set, VP8 included, though nothing
// here depacketizes or decodes it. Checked against what the app stated for the dev node's router
// (testdata).
//
// Its decoders' (a run that decodes what it watches): only the router's entries whose codec this
// machine decodes, as the decode probe answered, since a codec stated and not decoded is a stream
// nobody sees. Each keeps Chromium's parameters where Chromium states the entry, so that this
// client widens nothing Chromium narrows; the router's plain H264 High, which Chromium does not
// state, is stated with the router's own parameters when it is decoded. Feedback and header
// extensions are Chromium's in both.

use pylon_media::video::decode::DecodeProbe;
use serde_json::{Value, json};

use crate::args::WatchVideo;

/// Chromium's receive feedback for every video codec, in its order (mediasoup-client keeps the
/// local order and drops what the router does not list).
const FEEDBACK: [(&str, &str); 5] = [
    ("goog-remb", ""),
    ("transport-cc", ""),
    ("ccm", "fir"),
    ("nack", ""),
    ("nack", "pli"),
];

/// The video header extensions Chromium's receiver matches on the router's: those the router
/// lists both ways.
const EXTENSIONS: [&str; 5] = [
    "urn:ietf:params:rtp-hdrext:sdes:mid",
    "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
    "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
    "urn:3gpp:video-orientation",
    "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay",
];

/// Chromium's own parameters for the router's entry `codec`, or `None` when Chromium states no
/// codec that matches it. H264 matches by profile (the profile_idc and constraint byte of
/// `profile-level-id`) in packetization mode 1; Chromium's High is Constrained High (`640c1f`),
/// which does not match a router's plain High entry.
fn chromium_parameters(codec: &Value) -> Option<Value> {
    let mime = codec["mimeType"].as_str()?.to_ascii_lowercase();
    let parameters = &codec["parameters"];
    let number = |key: &str| numeric_parameter(parameters, key);
    match mime.as_str() {
        "video/vp8" => Some(json!({})),
        "video/vp9" if number("profile-id") == Some(0) => Some(json!({ "profile-id": 0 })),
        "video/av1" if number("profile") == Some(0) => {
            Some(json!({ "level-idx": 5, "profile": 0, "tier": 0 }))
        }
        "video/h264" if number("packetization-mode") == Some(1) => {
            let profile = parameters["profile-level-id"].as_str().unwrap_or("42001f");
            let local = match profile.get(..4)?.to_ascii_lowercase().as_str() {
                "4200" => "42001f",
                "42e0" => "42e01f",
                "4d00" => "4d001f",
                "640c" => "640c1f",
                "f400" => "f4001f",
                _ => return None,
            };
            Some(json!({
                "level-asymmetry-allowed": 1,
                "packetization-mode": 1,
                "profile-level-id": local,
            }))
        }
        _ => None,
    }
}

/// A codec parameter that is a number, or a number given as text, as the receive session reads
/// it: 0 when the entry has none, `None` when it is neither.
fn numeric_parameter(parameters: &Value, key: &str) -> Option<u64> {
    match &parameters[key] {
        Value::Null => Some(0),
        Value::String(text) => text.parse().ok(),
        value => value.as_u64(),
    }
}

/// H264 High 4:4:4 Predictive's profile_idc: not 8-bit 4:2:0, which is all that is decoded here.
const H264_HIGH_444: u32 = 0xf4;

/// The receive session's name of the codec of the router's entry `codec` (`"H264"`, `"H264High"`,
/// `"VP9"`, `"AV1"`), as it decides it: H264 in packetization mode 1 is `H264High` when its
/// profile is High and not Constrained High, else `H264`; VP9 profile 0; AV1 profile 0. `None` for
/// anything it does not receive, and for H264 High 4:4:4, which the receive session would take
/// for H264 but nothing here decodes.
pub fn received_name(codec: &Value) -> Option<&'static str> {
    let mime = codec["mimeType"].as_str()?.to_ascii_lowercase();
    let parameters = &codec["parameters"];
    let number = |key: &str| numeric_parameter(parameters, key);
    match mime.as_str() {
        "video/h264" if number("packetization-mode") == Some(1) => {
            let profile = parameters["profile-level-id"]
                .as_str()
                .and_then(|id| u32::from_str_radix(id, 16).ok())?;
            if profile >> 16 == H264_HIGH_444 {
                return None;
            }
            let high = profile >> 16 == 0x64 && (profile >> 8) & 0x0c != 0x0c;
            Some(if high { "H264High" } else { "H264" })
        }
        "video/vp9" if number("profile-id") == Some(0) => Some("VP9"),
        "video/av1" if number("profile") == Some(0) => Some("AV1"),
        _ => None,
    }
}

/// The parameters to state for the router's entry `codec` when its codec is among `decoded`
/// (receive names): Chromium's where Chromium states the entry, else the router's own for H264
/// High.
fn decoded_parameters(codec: &Value, decoded: &[&str]) -> Option<Value> {
    let name = received_name(codec)?;
    if !decoded.contains(&name) {
        return None;
    }
    chromium_parameters(codec).or_else(|| {
        (name == "H264High").then(|| {
            json!({
                "level-asymmetry-allowed": 1,
                "packetization-mode": 1,
                "profile-level-id": codec["parameters"]["profile-level-id"],
            })
        })
    })
}

/// The video codecs (each with its RTX) and video header extensions to state for `router`: Chromium's
/// whole set.
pub fn video_receive_capabilities(router: &Value) -> (Vec<Value>, Vec<Value>) {
    receive_capabilities(router, chromium_parameters, false)
}

/// The same, but only the codecs among `decoded` (receive names, `received_name`), and of those
/// only the ones the router gives an RTX entry, without which the receive session takes no
/// video codec. With none stated, no video header extension is stated either.
pub fn decoded_receive_capabilities(router: &Value, decoded: &[&str]) -> (Vec<Value>, Vec<Value>) {
    let (codecs, extensions) =
        receive_capabilities(router, |codec| decoded_parameters(codec, decoded), true);
    if codecs.is_empty() {
        return (Vec::new(), Vec::new());
    }
    (codecs, extensions)
}

/// The video codecs and header extensions to state for `router`: each entry `parameters` gives
/// parameters for, with them; with `needs_rtx`, only those the router lists an RTX entry for.
fn receive_capabilities(
    router: &Value,
    parameters_of: impl Fn(&Value) -> Option<Value>,
    needs_rtx: bool,
) -> (Vec<Value>, Vec<Value>) {
    let entries = |key: &str| router[key].as_array().cloned().unwrap_or_default();
    let codecs = entries("codecs");
    let mut stated = Vec::new();
    for codec in codecs.iter().filter(|c| c["kind"] == "video") {
        let mime = codec["mimeType"].as_str().unwrap_or_default();
        if mime.eq_ignore_ascii_case("video/rtx") {
            continue;
        }
        let Some(parameters) = parameters_of(codec) else {
            continue;
        };
        let pt = codec["preferredPayloadType"].clone();
        let rtx = codecs.iter().find(|c| {
            c["mimeType"]
                .as_str()
                .is_some_and(|m| m.eq_ignore_ascii_case("video/rtx"))
                && c["parameters"]["apt"] == pt
        });
        if needs_rtx && rtx.is_none() {
            continue;
        }
        let router_feedback = codec["rtcpFeedback"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let feedback: Vec<Value> = FEEDBACK
            .iter()
            .filter(|(kind, parameter)| {
                router_feedback.iter().any(|f| {
                    f["type"] == *kind && f["parameter"].as_str().unwrap_or_default() == *parameter
                })
            })
            .map(|(kind, parameter)| json!({ "type": kind, "parameter": parameter }))
            .collect();
        stated.push(json!({
            "kind": "video",
            "mimeType": mime,
            "preferredPayloadType": pt,
            "clockRate": codec["clockRate"],
            "parameters": parameters,
            "rtcpFeedback": feedback,
        }));
        if let Some(rtx) = rtx {
            stated.push(json!({
                "kind": "video",
                "mimeType": "video/rtx",
                "preferredPayloadType": rtx["preferredPayloadType"],
                "clockRate": rtx["clockRate"],
                "parameters": { "apt": pt },
                "rtcpFeedback": [],
            }));
        }
    }
    let extensions = entries("headerExtensions")
        .into_iter()
        .filter(|e| e["kind"] == "video" && e["direction"] == "sendrecv")
        .filter(|e| EXTENSIONS.contains(&e["uri"].as_str().unwrap_or_default()))
        .map(|e| {
            json!({
                "kind": "video",
                "uri": e["uri"],
                "preferredId": e["preferredId"],
                "preferredEncrypt": false,
                "direction": "sendrecv",
            })
        })
        .collect();
    (stated, extensions)
}

/// Which video set a watching client states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoSet {
    /// Chromium's whole set, so that a capture does not change what senders choose.
    Chromium,
    /// What this machine's decoders decode (receive names); empty when nothing can be decoded.
    Decoded(Vec<&'static str>),
}

/// What a run that watches states: Chromium's set when it captures, so that the capture sees what
/// the app's members are sent; else what its decoders decode (`decodes`, the probe's answer), which
/// is nothing when the probe did not answer or no picture can be put into a surface here.
pub fn stated_set(capture: bool, decodes: Option<&DecodeProbe>) -> VideoSet {
    if capture {
        return VideoSet::Chromium;
    }
    let decoded = decodes
        .filter(|probe| probe.surfaces)
        .map(|probe| {
            probe
                .decode
                .iter()
                .filter(|support| {
                    (support.hardware || support.software) && support.codec.received()
                })
                .map(|support| support.codec.name())
                .collect()
        })
        .unwrap_or_default();
    VideoSet::Decoded(decoded)
}

/// What a run receives of `watch`: all it asks, unless it states no video codec at all (it does not
/// capture, and nothing is decoded here), and then no video: a sink asked of the node for a stream
/// in no codec stated would only be refused, again at every snapshot.
pub fn watched(mut watch: WatchVideo, decodes: Option<&DecodeProbe>) -> WatchVideo {
    let set = stated_set(watch.capture.is_some(), decodes);
    if set == VideoSet::Decoded(Vec::new()) {
        watch.receive = false;
        watch.kinds.clear();
    }
    watch
}

/// `audio` (the capabilities stated for voices) with Chromium's video half added.
pub fn with_video(audio: Value, router: &Value) -> Value {
    with_half(audio, video_receive_capabilities(router))
}

/// `audio` with the video half of `set` added.
pub fn with_video_set(audio: Value, router: &Value, set: &VideoSet) -> Value {
    match set {
        VideoSet::Chromium => with_video(audio, router),
        VideoSet::Decoded(decoded) => {
            with_half(audio, decoded_receive_capabilities(router, decoded))
        }
    }
}

/// `audio` with `codecs` and `extensions` added after its own.
fn with_half(mut audio: Value, (codecs, extensions): (Vec<Value>, Vec<Value>)) -> Value {
    for (key, added) in [("codecs", codecs), ("headerExtensions", extensions)] {
        if let Some(list) = audio[key].as_array_mut() {
            list.extend(added);
        } else {
            audio[key] = Value::Array(added);
        }
    }
    audio
}

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata(name: &str) -> Value {
        let path = format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn for_the_dev_nodes_router_the_video_half_is_what_the_apps_chromium_stated() {
        let router = testdata("router-rtp-capabilities-dev-node.json");
        let app = testdata("chromium-video-receive-capabilities-dev-node.json");
        let (codecs, extensions) = video_receive_capabilities(&router);
        assert_eq!(Value::Array(codecs), app["codecs"]);
        assert_eq!(Value::Array(extensions), app["headerExtensions"]);
    }

    #[test]
    fn the_video_half_is_added_after_the_voices() {
        let router = testdata("router-rtp-capabilities-dev-node.json");
        let audio = json!({ "codecs": [{ "kind": "audio" }], "headerExtensions": [] });
        let both = with_video(audio, &router);
        assert_eq!(both["codecs"][0]["kind"], "audio");
        assert_eq!(both["codecs"].as_array().unwrap().len(), 9);
        assert_eq!(both["headerExtensions"].as_array().unwrap().len(), 5);
    }

    fn codec_names(codecs: &[Value]) -> Vec<String> {
        codecs
            .iter()
            .map(|c| {
                let id = c["parameters"]["profile-level-id"]
                    .as_str()
                    .map_or_else(String::new, |id| format!(" {id}"));
                format!(
                    "{} {}{id}",
                    c["mimeType"].as_str().unwrap(),
                    c["preferredPayloadType"]
                )
            })
            .collect()
    }

    #[test]
    fn decoding_everything_here_states_the_routers_entries_but_vp8_with_chromiums_parameters_and_plain_high_with_the_routers()
     {
        let router = testdata("router-rtp-capabilities-dev-node.json");
        let app = testdata("chromium-video-receive-capabilities-dev-node.json");
        let (codecs, extensions) =
            decoded_receive_capabilities(&router, &["H264", "H264High", "VP9", "AV1"]);
        assert_eq!(
            codec_names(&codecs),
            [
                "video/AV1 101",
                "video/rtx 102",
                "video/VP9 103",
                "video/rtx 104",
                "video/H264 105 42001f",
                "video/rtx 106",
                "video/H264 107 640034",
                "video/rtx 108",
            ]
        );
        // What Chromium states too is stated as Chromium states it.
        let chromium = app["codecs"].as_array().unwrap();
        for codec in &codecs[..6] {
            assert!(chromium.contains(codec), "{codec}");
        }
        assert_eq!(codecs[6]["parameters"]["packetization-mode"], 1);
        assert_eq!(codecs[6]["rtcpFeedback"], codecs[4]["rtcpFeedback"]);
        assert_eq!(codecs[7]["parameters"]["apt"], 107);
        assert_eq!(Value::Array(extensions), app["headerExtensions"]);
    }

    #[test]
    fn a_codec_not_decoded_here_is_not_stated() {
        let router = testdata("router-rtp-capabilities-dev-node.json");
        let (codecs, extensions) = decoded_receive_capabilities(&router, &["H264"]);
        assert_eq!(
            codec_names(&codecs),
            ["video/H264 105 42001f", "video/rtx 106"]
        );
        assert_eq!(extensions.len(), 5);
        assert!(decoded_receive_capabilities(&router, &[]).0.is_empty());
        let audio = json!({ "codecs": [{ "kind": "audio" }], "headerExtensions": [] });
        let both = with_video_set(audio, &router, &VideoSet::Decoded(vec!["VP9"]));
        assert_eq!(both["codecs"].as_array().unwrap().len(), 3);
        assert_eq!(both["codecs"][1]["mimeType"], "video/VP9");
    }

    #[test]
    fn each_router_entry_is_named_as_the_receive_session_names_its_codec() {
        let h264 = |mode: Value, id: &str| json!({ "mimeType": "video/H264", "parameters": { "packetization-mode": mode, "profile-level-id": id } });
        assert_eq!(received_name(&h264(json!(1), "42e01f")), Some("H264"));
        assert_eq!(received_name(&h264(json!(1), "4d001f")), Some("H264"));
        // Constrained High is not the router's High entry.
        assert_eq!(received_name(&h264(json!(1), "640c1f")), Some("H264"));
        assert_eq!(received_name(&h264(json!(1), "640034")), Some("H264High"));
        assert_eq!(received_name(&h264(json!("1"), "640034")), Some("H264High"));
        assert_eq!(received_name(&h264(json!(0), "42e01f")), None);
        let other =
            |mime: &str, parameters: Value| json!({ "mimeType": mime, "parameters": parameters });
        assert_eq!(received_name(&other("video/VP9", json!({}))), Some("VP9"));
        assert_eq!(
            received_name(&other("video/VP9", json!({ "profile-id": 2 }))),
            None
        );
        assert_eq!(
            received_name(&other("video/AV1", json!({ "profile": 0 }))),
            Some("AV1")
        );
        assert_eq!(
            received_name(&other("video/AV1", json!({ "profile": 1 }))),
            None
        );
        assert_eq!(received_name(&other("video/VP8", json!({}))), None);
    }

    #[test]
    fn a_capture_states_chromiums_set_and_a_decoding_run_what_its_decoders_decode() {
        use pylon_media::{RecvCodec, video::decode::CodecSupport};
        let support = |codec, hardware, software| CodecSupport {
            codec,
            hardware,
            software,
        };
        let probe = DecodeProbe {
            decode: vec![
                support(RecvCodec::H264, true, true),
                support(RecvCodec::Vp9, false, true),
                support(RecvCodec::H265, true, false),
            ],
            surfaces: true,
        };
        assert_eq!(stated_set(true, Some(&probe)), VideoSet::Chromium);
        assert_eq!(stated_set(true, None), VideoSet::Chromium);
        // No H265 stream is received, decoded or not.
        assert_eq!(
            stated_set(false, Some(&probe)),
            VideoSet::Decoded(vec!["H264", "VP9"])
        );
        // An output that needs no surface of a GPU's takes what software decodes.
        assert_eq!(
            stated_set(false, Some(&pylon_media::video::decode::probe_software())),
            VideoSet::Decoded(vec!["H264", "H264High", "VP9", "AV1"])
        );
        let no_surfaces = DecodeProbe {
            surfaces: false,
            ..probe
        };
        assert_eq!(
            stated_set(false, Some(&no_surfaces)),
            VideoSet::Decoded(Vec::new())
        );
        assert_eq!(stated_set(false, None), VideoSet::Decoded(Vec::new()));
    }

    #[test]
    fn a_run_that_decodes_nothing_and_does_not_capture_asks_for_no_video() {
        use pylon_media::{RecvCodec, video::decode::CodecSupport};
        use pylon_voice_signal::SourceType;
        let watch = WatchVideo {
            receive: true,
            kinds: vec![SourceType::Webcam, SourceType::Stream],
            ..WatchVideo::default()
        };
        let nothing = DecodeProbe {
            decode: Vec::new(),
            surfaces: true,
        };
        assert!(!watched(watch.clone(), Some(&nothing)).receives());
        assert!(!watched(watch.clone(), None).receives());
        // On-demand receiving (receive: true, kinds empty) also clears when nothing is decoded.
        let on_demand = WatchVideo {
            receive: true,
            ..WatchVideo::default()
        };
        assert!(!watched(on_demand.clone(), Some(&nothing)).receives());
        // A capture states Chromium's set, so it still receives what it watches.
        let capture = WatchVideo {
            capture: Some("captures".into()),
            ..watch.clone()
        };
        assert_eq!(watched(capture.clone(), None), capture);
        let vp9 = DecodeProbe {
            decode: vec![CodecSupport {
                codec: RecvCodec::Vp9,
                hardware: false,
                software: true,
            }],
            surfaces: true,
        };
        assert_eq!(watched(watch.clone(), Some(&vp9)), watch);
        assert_eq!(watched(on_demand.clone(), Some(&vp9)), on_demand);
    }

    #[test]
    fn a_router_codec_without_rtx_is_not_stated_in_decoded_capabilities() {
        let router = json!({
            "codecs": [
                {
                    "kind": "video",
                    "mimeType": "video/VP9",
                    "preferredPayloadType": 103,
                    "clockRate": 90000,
                    "parameters": { "profile-id": 0 },
                    "rtcpFeedback": []
                }
            ],
            "headerExtensions": []
        });
        let (codecs, _) = decoded_receive_capabilities(&router, &["VP9"]);
        assert!(
            codecs.is_empty(),
            "the receive session refuses any video codec without RTX: got {codecs:?}"
        );
    }

    #[test]
    fn string_numeric_parameters_are_accepted_for_h264_and_rejected_for_unsupported_vp9_profile() {
        let router = json!({
            "codecs": [
                {
                    "kind": "video",
                    "mimeType": "video/H264",
                    "preferredPayloadType": 105,
                    "clockRate": 90000,
                    "parameters": {
                        "level-asymmetry-allowed": 1,
                        "packetization-mode": "1",
                        "profile-level-id": "420034"
                    },
                    "rtcpFeedback": []
                },
                {
                    "kind": "video",
                    "mimeType": "video/rtx",
                    "preferredPayloadType": 106,
                    "clockRate": 90000,
                    "parameters": { "apt": 105 },
                    "rtcpFeedback": []
                },
                {
                    "kind": "video",
                    "mimeType": "video/VP9",
                    "preferredPayloadType": 103,
                    "clockRate": 90000,
                    "parameters": { "profile-id": "2" },
                    "rtcpFeedback": []
                },
                {
                    "kind": "video",
                    "mimeType": "video/rtx",
                    "preferredPayloadType": 104,
                    "clockRate": 90000,
                    "parameters": { "apt": 103 },
                    "rtcpFeedback": []
                }
            ],
            "headerExtensions": []
        });
        let (decoded, _) = decoded_receive_capabilities(&router, &["H264", "VP9"]);
        let (chromium, _) = video_receive_capabilities(&router);
        assert_eq!(
            (
                codec_names(&decoded),
                chromium.iter().any(|c| c["mimeType"] == "video/VP9"),
            ),
            (
                vec![
                    "video/H264 105 42001f".to_string(),
                    "video/rtx 106".to_string()
                ],
                false,
            ),
            "H264 with string packetization-mode \"1\" must be stated and VP9 with string profile-id \"2\" must not be treated as profile 0"
        );
    }

    #[test]
    fn h264_high_444_profile_is_not_stated_as_decodable() {
        let router = json!({
            "codecs": [
                {
                    "kind": "video",
                    "mimeType": "video/H264",
                    "preferredPayloadType": 105,
                    "clockRate": 90000,
                    "parameters": {
                        "level-asymmetry-allowed": 1,
                        "packetization-mode": 1,
                        "profile-level-id": "f4001f"
                    },
                    "rtcpFeedback": []
                },
                {
                    "kind": "video",
                    "mimeType": "video/rtx",
                    "preferredPayloadType": 106,
                    "clockRate": 90000,
                    "parameters": { "apt": 105 },
                    "rtcpFeedback": []
                }
            ],
            "headerExtensions": []
        });
        let (codecs, _) = decoded_receive_capabilities(&router, &["H264", "H264High"]);
        assert!(
            codecs.is_empty(),
            "H264 High 4:4:4 (f4001f) is not 8-bit 4:2:0 and cannot be decoded here: got {codecs:?}"
        );
    }

    #[test]
    fn an_empty_decoded_video_set_states_no_video_header_extensions() {
        let router = testdata("router-rtp-capabilities-dev-node.json");
        let (codecs, extensions) = decoded_receive_capabilities(&router, &[]);
        assert!(codecs.is_empty());
        assert!(
            extensions.is_empty(),
            "no video header extensions should be stated when no video codec is decoded: got {extensions:?}"
        );
    }
}
