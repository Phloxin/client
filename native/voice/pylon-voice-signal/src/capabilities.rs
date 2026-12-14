// The RTP capabilities SetCapabilities carries, for a client that sends and receives Opus only.
//
// The Electron client sends mediasoup-client's `device.recvRtpCapabilities`: the router's
// capabilities (RoutingParams) narrowed to what the browser can receive. For each codec the
// browser has, that is the router's entry (its payload type and parameters); for each header
// extension both know, the router's entry with its direction seen from the client (the router's
// sendrecv stays sendrecv, its sendonly is the client's recvonly) and only those the client
// receives (sendrecv, recvonly). Doing the same with Opus as the only codec gives the router's
// Opus entry and its audio header extensions, of which this client keeps the ones its receiving
// session reads (`RECEIVED_EXTENSIONS`): a header extension in the capabilities is one the node's
// consumers write on every packet. No video codec: the node leaves a member that decodes no video
// out of the channel's codec choice.

use std::fmt;

use serde_json::{Value, json};

/// The audio header extensions the receiving session reads: the mid and the transport-wide
/// sequence number, which str0m reads on every packet, and the sender's audio level, handed out
/// with each packet. abs-capture-time, playout-delay and mediasoup's packet-id are left out: nothing
/// reads them, and each would add bytes to every packet.
pub const RECEIVED_EXTENSIONS: [&str; 3] = [
    "urn:ietf:params:rtp-hdrext:sdes:mid",
    "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
    "urn:ietf:params:rtp-hdrext:ssrc-audio-level",
];

/// The router's capabilities offer no 48 kHz stereo Opus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoOpus;

impl fmt::Display for NoOpus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the router's RTP capabilities have no 48 kHz stereo audio/opus codec")
    }
}

impl std::error::Error for NoOpus {}

/// The receive capabilities of an Opus-only client, from the router's capabilities
/// (RoutingParams' `router_capabilities`). Of the router's Opus entries only its first 48 kHz
/// stereo one, the one pylon-media's receiving session accepts a consumer of: with any other
/// entry offered too, the node could make a consumer on it that the session refuses.
pub fn opus_receive_capabilities(router_capabilities: &Value) -> Result<Value, NoOpus> {
    let entries = |key: &str| {
        router_capabilities
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let is_audio = |entry: &Value| entry.get("kind").and_then(Value::as_str) == Some("audio");

    let opus = entries("codecs")
        .iter()
        .find(|codec| {
            is_audio(codec)
                && codec
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .is_some_and(|mime| mime.eq_ignore_ascii_case("audio/opus"))
                && codec.get("clockRate").and_then(Value::as_u64) == Some(48_000)
                && codec.get("channels").and_then(Value::as_u64) == Some(2)
        })
        .ok_or(NoOpus)?;
    let codecs = vec![opus.clone()];

    let header_extensions: Vec<Value> = entries("headerExtensions")
        .iter()
        .filter(|extension| is_audio(extension))
        .filter(|extension| {
            extension
                .get("uri")
                .and_then(Value::as_str)
                .is_some_and(|uri| RECEIVED_EXTENSIONS.contains(&uri))
        })
        .filter_map(|extension| {
            let direction = match extension.get("direction").and_then(Value::as_str) {
                Some("sendrecv") => "sendrecv",
                Some("sendonly") => "recvonly",
                _ => return None,
            };
            let mut extension = extension.clone();
            extension["direction"] = json!(direction);
            Some(extension)
        })
        .collect();

    Ok(json!({ "codecs": codecs, "headerExtensions": header_extensions }))
}
