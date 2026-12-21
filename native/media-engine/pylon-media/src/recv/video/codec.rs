// The codec of a received picture stream, apart from the sending side's `VideoCodec`: a sending
// codec is not a receiving one, and the receiving side carries codecs the encoder never makes.

use serde::{Serialize, Serializer};

/// The codec of a received picture stream: carried by sinks, frames, decoders and stats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecvCodec {
    /// H264 Constrained Baseline (any H264 entry that is not High), packetization mode 1.
    H264,
    /// H264 High, the router's High entry. Depacketized, opened and decoded as H264.
    H264High,
    /// VP9 Profile 0, spatial and temporal layers.
    Vp9,
    /// AV1 Profile 0, one spatial layer.
    Av1,
    /// H265. Named so that sinks, frames, decoders and stats carry it unchanged when it is
    /// received; refused by `add_video_sink` today.
    H265,
}

impl RecvCodec {
    /// The name in the protocol (`"H264"`, `"H264High"`, `"VP9"`, `"AV1"`, `"H265"`).
    pub fn name(self) -> &'static str {
        match self {
            RecvCodec::H264 => "H264",
            RecvCodec::H264High => "H264High",
            RecvCodec::Vp9 => "VP9",
            RecvCodec::Av1 => "AV1",
            RecvCodec::H265 => "H265",
        }
    }

    /// The codec id of the frame AAD: H264 and H264High are `Codec::H264`.
    pub fn e2ee(self) -> pylon_e2ee::Codec {
        match self {
            RecvCodec::H264 | RecvCodec::H264High => pylon_e2ee::Codec::H264,
            RecvCodec::Vp9 => pylon_e2ee::Codec::Vp9,
            RecvCodec::Av1 => pylon_e2ee::Codec::Av1,
            RecvCodec::H265 => pylon_e2ee::Codec::H265,
        }
    }

    /// Whether a sink of it is received today: every one but `H265`.
    pub fn received(self) -> bool {
        !matches!(self, RecvCodec::H265)
    }

    /// The H26x family, whose NAL handling (and the depacketizer) is shared.
    pub fn is_h26x(self) -> bool {
        matches!(self, RecvCodec::H264 | RecvCodec::H264High | RecvCodec::H265)
    }
}

impl Serialize for RecvCodec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_aad_codecs_and_families() {
        let all = [RecvCodec::H264, RecvCodec::H264High, RecvCodec::Vp9, RecvCodec::Av1, RecvCodec::H265];
        assert_eq!(all.map(RecvCodec::name), ["H264", "H264High", "VP9", "AV1", "H265"]);
        // High is sealed as H264: the sender's AAD names the bitstream, not the profile.
        assert_eq!(
            all.map(RecvCodec::e2ee),
            [pylon_e2ee::Codec::H264, pylon_e2ee::Codec::H264, pylon_e2ee::Codec::Vp9, pylon_e2ee::Codec::Av1, pylon_e2ee::Codec::H265]
        );
        assert_eq!(all.map(RecvCodec::received), [true, true, true, true, false]);
        assert_eq!(all.map(RecvCodec::is_h26x), [true, true, false, false, true]);
        assert_eq!(serde_json::to_value(RecvCodec::H264High).unwrap(), serde_json::json!("H264High"));
    }
}
