//! A voice call's remote audio, from Opus RTP packets to the samples a device plays: the Opus
//! decoder, a jitter buffer per remote speaker (`PlayoutStream`) and the mixer that sums them
//! (`Mixer`). Output everywhere is 48 kHz stereo, interleaved `f32`.
//!
//! No I/O, no threads and no clock of its own: callers insert each packet with the time it came
//! and pull samples with the time they play and the time of the pull on the clock the arrival
//! times were read from. Pulling allocates nothing, takes no lock, logs nothing and makes no
//! system call once the streams are set up, so it can run on the device's real-time thread.
//!
//! The senders are Chromium and this client: Opus at 48 kHz in 20 ms frames, in-band FEC on,
//! DTX on, mono or stereo. With DTX a sender sends one packet of at most two bytes when it falls
//! silent and then nothing (but a refresh frame about every 400 ms) until it has sound again.

mod buffer;
mod jitter;
pub mod mixer;
pub mod opus;
pub mod received;
pub mod stream;
mod stretch;

pub use {
    mixer::Mixer,
    opus::{OpusDecoder, OpusError},
    received::{AudioLevel, Received},
    stream::{
        FrameEvent, FrameKind, Insert, Packet, PlayedSample, PlayoutConfig, PlayoutStats,
        PlayoutStream,
    },
};

/// The output's sample rate, and the RTP clock of Opus.
pub const SAMPLE_RATE: u32 = 48_000;
/// The output's channels, interleaved.
pub const CHANNELS: usize = 2;
