// From a video sink's ordered RTP packets to the frames its sender sealed, still encrypted: one
// depacketizer per sink, owned by the sink's worker. Each codec's RTP payload format has its own.

use std::{fmt, time::Instant};

use super::{RecvCodec, av1, h26x, vp9};

/// A frame larger than this is not one: no sender's picture comes near it, and a frame never ended
/// must not grow without end.
pub(super) const LONGEST_FRAME: usize = 16 << 20;

/// One RTP packet of a video sink, as the packet buffer hands it on: in sequence order, each
/// sequence number once, retransmissions already in their place.
#[derive(Clone, Copy, Debug)]
pub struct RtpIn<'a> {
    /// The sequence number unwrapped across its wraps (str0m's `seq_no`).
    pub seq: u64,
    /// The RTP timestamp as on the wire, 90 kHz.
    pub rtp_time: u32,
    pub marker: bool,
    /// The payload, still encrypted (the E2EE trailer is in the frame, not the packet).
    pub payload: &'a [u8],
    /// When its datagram was read from the socket.
    pub arrival: Instant,
}

/// One encrypted frame the depacketizer finished: a whole frame of a codec without spatial
/// layers, or one spatial layer's frame of a picture. Each is opened on its own, because each
/// was sealed on its own (one encoded frame per spatial layer in Chromium's encoded transform).
pub struct LayerFrame {
    pub rtp_time: u32,
    pub first_seq: u64,
    pub last_seq: u64,
    /// The spatial layer, 0 for a codec or stream without spatial layers.
    pub spatial: u8,
    /// The temporal layer, when the clear bytes say it (VP9's descriptor, an AV1 OBU extension
    /// header); `None` otherwise.
    pub temporal: Option<u8>,
    /// The picture is a key picture: decodable with nothing before it (H26x: an IDR slice;
    /// VP9: neither predicted from an earlier picture (P clear) nor from a lower layer of its own
    /// picture (D clear), so the upper layers of a key picture are not key frames; AV1: the
    /// aggregation header's N bit, a new coded video sequence). Read from what stays clear, so it is
    /// known before opening.
    pub key: bool,
    /// The last frame of its picture: H26x and AV1 always; VP9 the descriptor's end of a layer
    /// frame on the packet with the marker bit (the highest layer the node forwards).
    pub end_of_picture: bool,
    pub first_arrival: Instant,
    pub last_arrival: Instant,
    /// The frame as the sender sealed it, as `pylon_e2ee` opens it for the codec: H26x an
    /// Annex-B access unit (4-byte start codes before each NAL unit: single NAL units, the units
    /// of an aggregation packet, a fragmented unit put together); VP9 the frame's bytes, start to
    /// end of the layer frame; AV1 the temporal unit's OBUs, each with its size field.
    pub data: Vec<u8>,
}

// The bytes are left out: what a frame holds is never logged, sealed or not.
impl fmt::Debug for LayerFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LayerFrame")
            .field("rtp_time", &self.rtp_time)
            .field("first_seq", &self.first_seq)
            .field("last_seq", &self.last_seq)
            .field("spatial", &self.spatial)
            .field("temporal", &self.temporal)
            .field("key", &self.key)
            .field("end_of_picture", &self.end_of_picture)
            .field("bytes", &self.data.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DepacketizeError {
    /// The payload does not follow the codec's RTP payload format. The packet is dropped and the
    /// frame it was part of given up.
    Malformed(&'static str),
    /// The stream is not what is received here (AV1 with spatial layers, seen in a clear OBU
    /// extension header with a spatial id above 0): the sink cannot go on.
    NotReceived(&'static str),
}

/// Turns one sink's ordered packets into encrypted frames. Owned by the sink's worker; one per
/// sink, never shared.
pub trait Depacketizer: Send {
    /// One packet, in order. Frames it finishes are pushed to `out`, in decode order. A frame
    /// is finished by its own end (the codec's end bit or the marker), or by the first packet of
    /// a later timestamp, which then also starts the next frame.
    fn push(&mut self, packet: &RtpIn<'_>, out: &mut Vec<LayerFrame>) -> Result<(), DepacketizeError>;
    /// Packets before the next one pushed are missing for good: whatever is partly built is
    /// dropped, and frames are emitted again from the next frame's start.
    fn gap(&mut self);
    /// Whether a frame has begun whose end did not come yet.
    fn unfinished(&self) -> bool;
}

/// The depacketizer for a sink's codec.
pub fn depacketizer(codec: RecvCodec) -> Box<dyn Depacketizer> {
    match codec {
        RecvCodec::H264 | RecvCodec::H264High => Box::new(h26x::H26xDepacketizer::<h26x::H264>::default()),
        RecvCodec::Vp9 => Box::new(vp9::Vp9Depacketizer::default()),
        RecvCodec::Av1 => Box::new(av1::Av1Depacketizer::default()),
        // Refused by `add_video_sink` before a sink of it exists. Should one come all the same,
        // its first packet fails the sink instead of anything half-working.
        RecvCodec::H265 => Box::new(Refused("H265 is not depacketized here")),
    }
}

/// A depacketizer for a codec not depacketized here: its first packet ends the sink.
pub(super) struct Refused(pub &'static str);

impl Depacketizer for Refused {
    fn push(&mut self, _packet: &RtpIn<'_>, _out: &mut Vec<LayerFrame>) -> Result<(), DepacketizeError> {
        Err(DepacketizeError::NotReceived(self.0))
    }

    fn gap(&mut self) {}

    fn unfinished(&self) -> bool {
        false
    }
}
