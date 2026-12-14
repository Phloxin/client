// Video codec names against mediasoup's codec entries. The node names a channel's codecs by its
// ladder (VideoCodec); mediasoup names them by mime type. H264High and H264 share a mime type:
// the router lists H264 twice, told apart by the entry's profile-level-id.

use serde_json::Value;

use crate::message::VideoCodec;

/// The ladder, best first.
pub const VIDEO_CODECS: [VideoCodec; 5] = [
    VideoCodec::Av1,
    VideoCodec::Vp9,
    VideoCodec::H264High,
    VideoCodec::H264,
    VideoCodec::Vp8,
];

/// A codec's lowercase mime type.
pub fn video_codec_mime(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::Av1 => "video/av1",
        VideoCodec::Vp9 => "video/vp9",
        VideoCodec::H264High | VideoCodec::H264 => "video/h264",
        VideoCodec::Vp8 => "video/vp8",
    }
}

/// A mediasoup mime type ("video/AV1") as a codec, or `None` for one off the ladder. A mime type
/// alone names the plain codec: video/h264 is H264, never H264High, which only a codec entry's
/// profile can say (`video_codec_of`).
pub fn video_codec_for_mime(mime_type: &str) -> Option<VideoCodec> {
    let mime = mime_type.to_ascii_lowercase();
    VIDEO_CODECS
        .into_iter()
        .find(|&codec| codec != VideoCodec::H264High && video_codec_mime(codec) == mime)
}

/// The level_idc values of the H264 levels, as the node's profile-level-id parser knows them
/// (level 1b is 11 with a constraint flag that High never carries).
const H264_LEVELS: [u8; 16] = [
    10, 11, 12, 13, 20, 21, 22, 30, 31, 32, 40, 41, 42, 50, 51, 52,
];

/// Whether an H264 profile-level-id ("640034") is the High profile as the node reads it (the
/// h264-profile-level-id crate): six hex digits, profile_idc 0x64 with profile_iop 0x00, and a
/// level_idc that is an H264 level. Constrained High (profile_iop 0x0c) is a profile of its own,
/// which mediasoup does not pair with High; any other profile_iop, or an unknown level, does not
/// parse there, so the node does not take it as High either.
pub fn is_h264_high_profile_level_id(profile_level_id: &str) -> bool {
    if profile_level_id.len() != 6 || !profile_level_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(id) = u32::from_str_radix(profile_level_id, 16) else {
        return false;
    };
    id >> 8 == 0x6400 && H264_LEVELS.contains(&((id & 0xff) as u8))
}

/// The codec of one codec entry (`{ mimeType, parameters }`: a capability, or one of a source's
/// or sink's RTP codecs), or `None` for one off the ladder. H264 whose profile is High is
/// H264High, any other H264 is H264.
pub fn video_codec_of(codec: &Value) -> Option<VideoCodec> {
    let name = video_codec_for_mime(codec.get("mimeType")?.as_str()?)?;
    let high = codec
        .get("parameters")
        .and_then(|parameters| parameters.get("profile-level-id"))
        .and_then(Value::as_str)
        .is_some_and(is_h264_high_profile_level_id);
    Some(if name == VideoCodec::H264 && high {
        VideoCodec::H264High
    } else {
        name
    })
}

/// The codec RTP parameters carry: that of their first codec that is not RTX.
pub fn video_codec_of_rtp_parameters(rtp_parameters: &Value) -> Option<VideoCodec> {
    let codec = rtp_parameters
        .get("codecs")?
        .as_array()?
        .iter()
        .find(|entry| {
            entry
                .get("mimeType")
                .and_then(Value::as_str)
                .is_some_and(|mime| !mime.to_ascii_lowercase().ends_with("/rtx"))
        })?;
    video_codec_of(codec)
}
