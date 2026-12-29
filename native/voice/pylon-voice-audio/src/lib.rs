//! Everything of a voice call that is audio and not signalling, for whoever holds the call (the
//! media engine's sidecar, the headless client).
//!
//! - `VoiceAudio` owns the OS's devices: the microphone, the output, the loopback of the output
//!   for the `loopback` echo reference; it reopens them when they go, stands the default in for a
//!   chosen device that is missing and goes back to it, follows device changes and profile
//!   changes, and tells what happens as `AudioEvent`s.
//! - The microphone's chain runs on a thread of its own in every state (with no call, in a call,
//!   muted, monitored, between two sessions): capture callback → ring → chain → levels, speaking,
//!   figures → then the block goes to the encoder attached (`attach_encoder`,
//!   `encoder_source`), unless muted or monitored, and to the monitor while it is on (`chain`).
//! - The speaker's pull callback runs the mixer of every remote stream (voices, and the sound of
//!   streams) and the monitor (`playback`): the host feeds the receiving session's packets in
//!   through the `Feeder` and sets each stream's gain and mute, the output volume, deafen and the
//!   stream bus there; talking per sender comes back from it, and each stream's played time goes
//!   into the `Feeder::played_clocks` table, for the pictures that follow it.
//! - For tests, `VoiceAudio::open_with(.., Devices::Test)` opens every stream on made-up devices
//!   (a tone, silence, an output that throws its sound away) and nothing of the OS's.
//!
//! No async runtime, no TLS or MLS, nothing printed: std threads and channels. The real-time
//! callbacks never block, allocate, lock or log.
//!
//! Threads: `VoiceAudio`'s methods may be called from any thread (it is `Send` and `Sync`). The
//! `Feeder` belongs to one thread at a time, the one that drains the receiving session. Events
//! come on one `std::sync::mpsc::Receiver` for whoever reads them.

mod audio;
mod chain;
pub mod cue;
mod playback;
pub mod program;
mod reference;
mod revival;
mod test_devices;

use std::time::{Duration, Instant};

pub use audio::{
    AudioConfig, DeviceEntry, DeviceLists, DeviceState, ENCODER_SLOTS, LoopbackNote, LoopbackStep,
    MicConfig, StreamFigures, VoiceAudio, list_devices, loopback_step, watch_devices,
};
pub use audio_capture_core::{
    Device, DeviceInfo, DeviceList, DeviceWatch, StreamEvent, StreamInfo,
};
pub use chain::{BlockSink, ChainReport, MicLevel, MonitorBlock, RawCounts, Speaking};
pub use playback::{
    AudioSide, CallbackCounts, Feeder, FeederCounts, MAX_PACKET, MAX_STREAMS, OutputState, Report,
    StreamKind, playback,
};
pub use program::{
    CHANNELS as PROGRAM_CHANNELS, HELD_FILL, MAX_SOURCES as MAX_PROGRAM_SOURCES, ProgramFeed,
    ProgramFigures, ProgramSignal, ProgramSources, ProgramTap, RING_FRAMES as PROGRAM_RING_FRAMES,
    SAMPLE_RATE as PROGRAM_SAMPLE_RATE, program,
};
pub use pylon_voice_capture::{
    InputMode, NoiseSuppression, Profile, Settings, StageState, StageStates,
};
pub use pylon_voice_playout::{PlayoutConfig, PlayoutStats};
pub use reference::EchoReference;
pub use revival::{ReopenNote, ReopenState, Way, retry_delay};
pub use test_devices::{
    Devices, SLOW_OPEN, SLOW_OUTPUT_OPEN, TEST_OUTPUT, TEST_SILENCE, TEST_SLOW_OUTPUT,
    TEST_SLOW_TONE, TEST_TONE, test_device_list, test_device_lists,
};

/// What the audio tells its host.
#[derive(Debug, Clone)]
pub enum AudioEvent {
    /// Every 40 ms of captured audio, while the input runs.
    MicLevel(MicLevel),
    /// The chain's decisions, when either changes (both start `false`).
    MicSpeaking { sound: bool, talking: bool },
    /// Once a second of captured audio: the chain's figures.
    Chain(ChainReport),
    /// The device a side uses was opened (on whichever device: the default while it stands in)
    /// or lost. `id` and `name` as the lists name them, when known. `again`: nothing was opened,
    /// the device in use is told again because it was chosen once more.
    Device {
        way: Way,
        state: DeviceState,
        id: Option<String>,
        name: Option<String>,
        again: bool,
    },
    /// A device stream's own event, as the OS told it (with the device's name when known).
    Stream {
        way: Way,
        event: StreamEvent,
        name: Option<String>,
    },
    /// A stream's way back after it ended.
    Reopen(ReopenNote),
    /// The OS's device list, once at the start and on each change (`DeviceLists::from` for the
    /// sorted lists).
    DeviceList(DeviceList),
    /// The loopback reference following the output.
    EchoReference(LoopbackNote),
    /// Once a second: each running stream's figures.
    Figures(StreamFigures),
}

/// When the figures told every `interval` are next due, the ones due at `due` having been told
/// at `now`. Behind by a whole interval or more (the thread was stalled), the next is a full
/// interval from now.
pub(crate) fn next_report(due: Instant, now: Instant, interval: Duration) -> Instant {
    let next = due + interval;
    if next > now { next } else { now + interval }
}
