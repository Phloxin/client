//! The native media engine: transport (str0m), H264 and AV1 packetizers, frame encryption (pylon-e2ee)
//! and the sending loop, driven by a host through `Engine`, for the video and, on the same
//! transport, its audio. With the `encode` feature also the video pipeline: a test pattern through
//! libavcodec's VA-API H264 or AV1 encoder on Linux, its Quick Sync or NVENC H264 encoder on
//! Windows. With the `audio` feature the Opus encoder (libopus) and the test tone. Beside it
//! `RecvSession`, which receives the Opus of remote sources on a receive transport and hands out
//! each packet decrypted, and `MicSession`, which sends a microphone: one Opus stream on a send
//! transport of its own, sealed, with its level and libwebrtc's DTX. Both restart ICE on their
//! transport with the node's new credentials, keeping DTLS, SRTP and everything above.

#[cfg(all(feature = "crypto-aws-lc", feature = "crypto-rust"))]
compile_error!("enable exactly one of the features crypto-aws-lc and crypto-rust");
#[cfg(not(any(feature = "crypto-aws-lc", feature = "crypto-rust")))]
compile_error!("enable one of the features crypto-aws-lc and crypto-rust");

pub mod audio;
pub mod av1;
mod engine;
mod error;
#[cfg(feature = "files")]
pub mod file;
pub mod h264;
mod link;
pub mod memory;
mod mic;
mod params;
mod recv;
mod restart;
pub mod priority;
mod source;
#[cfg(any(test, feature = "stand-in"))]
pub mod stand_in;
mod sync;
pub mod video;
mod wait;
mod wire;

pub use engine::{
    AudioStats, CallNews, CloseReason, Engine, Event, IceState, KeyFrameKind, LayerCaps, Layers, PreviewFrame, PreviewTap, Stats, open_in_call,
};
pub use error::Error;
pub use mic::{MicEvent, MicOpened, MicOpus, MicParams, MicSession, MicStats};
pub use params::{AudioParams, Degrade, E2eeParams, KEY_LEN, OpenParams, Opened, SourceBinding, VideoCodec, VideoParams};
pub use link::RouteLost;
pub use restart::{ICE_RESTART_LIMIT, IceRestartOutcome};
pub use recv::{AudioLevel, AudioSinkParams, DecryptDrops, LayerSpan, ReceivedAudio, ReceivedFrame, RecvCodec, RecvEvent, RecvOpened, RecvParams, RecvSession, RecvStats, SenderReport, SenderReports, SinkE2ee, SinkId, SinkStats, TapStage, TappedPacket, VIDEO_FRAME_QUEUE, VideoSinkAdded, VideoSinkFailure, VideoSinkParams, VideoSinkStats};
pub use source::{CaptureReport, EncodedFrame, FileSource, FrameSink, PushError, Source, SourceControl, SourceReport, SyntheticSource};
pub use sync::{Played, PlayedClocks};

/// The crypto backend this build of str0m uses.
pub const CRYPTO_BACKEND: &str = if cfg!(feature = "crypto-rust") { "rust" } else { "aws-lc" };
