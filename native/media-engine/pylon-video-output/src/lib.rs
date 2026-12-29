// What the call's video presenter hands a decoded picture to: the picture as an output may read
// it, the hand-out, and the output itself. Types and traits only, so that an output can be built
// and tested without the media engine that decodes the pictures.

use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

/// One sink of a session, from `add_audio_sink` or `add_video_sink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct SinkId(pub u64);

/// A rectangle of a surface, in pixels from its top left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// ITU-T H.273 code points, as the bitstream states them; 2 (unspecified) where it does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorDescription {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
}

/// Stable identity of a surface across pool reallocations and size changes.
/// Pairing `surface_id` with a process-wide monotonic `pool_generation` prevents
/// cache collisions when FFmpeg recreates a frames context or `UploadPool`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferKey {
    pub pool_generation: u64,
    pub surface_id: u32,
    pub coded_width: u32,
    pub coded_height: u32,
}

/// Flags reported by a display layer about how a picture was presented.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentationFlags {
    pub vsync: bool,
    pub hw_clock: bool,
    pub zero_copy: bool,
}

/// Timing feedback reported by a display layer for one handed-out picture.
#[derive(Clone, Copy, Debug)]
pub struct DisplaySample {
    pub sink: SinkId,
    pub frame: u64,
    pub handout: Instant,
    pub presented: Instant,
    pub refresh_period: Option<Duration>,
    pub discarded: bool,
    pub flags: PresentationFlags,
}

/// Receives actual display presentation timestamps from a video layer so the presenter can
/// replace its static glass-latency estimate and align late-burst spacing to the refresh rate.
pub trait PresentationFeedback: Send + Sync + 'static {
    fn report(&self, sample: DisplaySample);
}

/// A decoded picture as an output may read it without knowing what holds it. Whatever holds the
/// picture's surface gives it back when the picture is dropped; nothing here reaches the surface
/// itself.
pub trait Picture: Send + 'static {
    /// The sink the picture belongs to.
    fn sink(&self) -> SinkId;
    /// Stable identity of the picture's backing surface across pool reallocations.
    fn buffer_key(&self) -> BufferKey;
    /// The surface's coded size, width and height; the picture is the `visible` part of it.
    fn coded_size(&self) -> (u32, u32);
    /// The picture's part of the surface (an odd size stays exact where the surface is rounded up).
    fn visible(&self) -> Rect;
    fn color(&self) -> ColorDescription;
    /// Decodable on its own.
    fn key(&self) -> bool;
    /// The picture's RTP timestamp, as it came.
    fn rtp_time(&self) -> u32;
    /// When the sender captured it, on this machine's wall clock, once the sender's clock is
    /// known from its reports.
    fn capture_time(&self) -> Option<SystemTime>;
    /// The arrival of the picture's first packet.
    fn arrival(&self) -> Instant;
    /// When decoding ended: the surface was ready, the GPU's work on it finished.
    fn decoded(&self) -> Instant;
    /// From the picture's first packet fed to the decoder to the surface ready.
    fn decode_time(&self) -> Duration;
}

/// One picture handed to an output at its time.
#[derive(Debug)]
pub struct PresentedFrame<P> {
    /// The picture's id: increasing in the process, never used twice.
    pub frame: u64,
    /// When it is shown, and the same in microseconds since the process's epoch (the clock of
    /// `t_ms`), increasing within a sink: what the output puts on the picture.
    pub presentation: Instant,
    pub timestamp_us: u64,
    pub picture: P,
}

/// Where pictures go at their presentation time.
///
/// Both methods are called on the presenter's thread, which serves every sink of the call: an
/// output that blocks delays every other picture's hand-out and the presenter's answers to the
/// process that owns it. So an output must not block: it queues the picture or drops it within
/// well under a millisecond, and takes no lock another thread may hold for long.
///
/// The output owns each picture, and with it the picture's surface, until it lets go. A sink's
/// surfaces are few: the pictures an output keeps are surfaces its decoder cannot decode into,
/// and a decoder that finds none drops pictures. An output keeps a picture only as long as it
/// needs it to show it.
///
/// Within a sink, pictures come in increasing `frame` and `timestamp_us`. Pictures past their
/// time come no closer together than the lesser of 12 ms and 0.7 of the stream's own picture
/// interval (the ones that would come closer are dropped before the output sees them); when the
/// presenter is full it hands out its oldest picture ahead of its time.
pub trait FrameOutput<P: Picture>: Send + 'static {
    /// A picture due now.
    fn present(&mut self, frame: PresentedFrame<P>);
    /// The sink is gone: pictures of it the output still holds may be dropped once no one uses
    /// them; no more come.
    fn sink_removed(&mut self, sink: SinkId);
}
