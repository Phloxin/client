// The captures a share is taken from and the sources built from them: what the share's state
// machine asks of them and of the engine that sends them, and what they tell it. The machine
// holds none of them, only their numbers, so everything it decides can be run against a script.
//
// A number is never given again. News under one the machine has let go of is old and is ignored.

use pylon_media::{
    AudioParams, Degrade, Event, OpenParams, Opened, VideoCodec,
    video::{EncoderChoice, capture::CaptureEvent},
};
use pylon_voice_e2ee::{EngineId, EngineKey, EngineKeyError, SendingKey};
use serde_json::Value;

use super::plan::{CaptureTarget, SoundMode};
use crate::e2ee::Call;

/// One capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureId(pub u64);

/// One source built from a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceId(pub u64);

/// One engine and its transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SenderId(pub u64);

/// How a capture is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSpec {
    pub target: CaptureTarget,
    /// The encoder its first source is to have. On Linux a capture for `Software` hands out memory
    /// from its first picture; one for `Hardware` can be changed to that later.
    pub choice: EncoderChoice,
    /// The most frames a second it is ever asked for.
    pub max_fps: u32,
    /// What lets the desktop's dialog be left out, from the capture before.
    pub restore_token: Option<String>,
}

/// What a source is built with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePlan {
    pub capture: CaptureId,
    pub fps: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub max_bitrate: u64,
    pub codec: VideoCodec,
    /// `Software` takes the capture's pictures from memory: a capture that hands out GPU buffers
    /// is asked for memory first.
    pub choice: EncoderChoice,
    pub degrade: Degrade,
}

impl SourcePlan {
    /// Whether a running source of this plan does for `other`. Its codec changes by the engine's
    /// word and its bitrate is capped by the engine: neither needs another source.
    pub fn does_for(&self, other: &SourcePlan) -> bool {
        self.capture == other.capture
            && self.fps == other.fps
            && self.max_width == other.max_width
            && self.max_height == other.max_height
            && self.choice == other.choice
            && self.degrade == other.degrade
    }
}

/// What a capture tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureNews {
    /// The person chose, or the capture of what was named runs: its size.
    Ready {
        width: u32,
        height: u32,
        restore_token: Option<String>,
    },
    /// The person said no. Only a desktop with a dialog of its own says this: Linux.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Cancelled,
    Failed(String),
    Changed {
        width: u32,
        height: u32,
    },
    /// What was captured went away.
    Ended,
}

impl From<CaptureEvent> for CaptureNews {
    fn from(event: CaptureEvent) -> Self {
        match event {
            CaptureEvent::Ready(info) => CaptureNews::Ready {
                width: info.width,
                height: info.height,
                #[cfg(target_os = "linux")]
                restore_token: info.restore_token,
                #[cfg(not(target_os = "linux"))]
                restore_token: None,
            },
            #[cfg(target_os = "linux")]
            CaptureEvent::Cancelled => CaptureNews::Cancelled,
            CaptureEvent::Failed(message) => CaptureNews::Failed(message),
            CaptureEvent::Changed { width, height } => CaptureNews::Changed { width, height },
            CaptureEvent::Ended => CaptureNews::Ended,
        }
    }
}

/// What the captures, the source builder and the engines tell the share.
#[derive(Debug)]
pub enum ShareInput {
    Capture(CaptureId, CaptureNews),
    /// A source is built, or why not.
    Source(SourceId, Result<(), String>),
    Engine(SenderId, Box<Event>),
    /// The engine's events ended without its `Closed`: it panicked.
    EngineLost(SenderId),
    /// The close asked for is done.
    EngineClosed(SenderId),
}

/// The captures, sources and engines of a share. Nothing here waits: what takes time runs off the
/// call's task and comes back as a `ShareInput`. An engine that has stopped answers with an error
/// and says so in its events, so an error of an order that cannot be refused otherwise needs no
/// answer of its own.
pub trait ShareMedia {
    /// The codecs this machine encodes a share in with the encoder of `choice`
    /// (`video::share_codecs`), known by now: this is asked on the call's task.
    fn codecs(&self, choice: EncoderChoice) -> Vec<VideoCodec>;

    /// Opens a capture; `ShareInput::Capture` tells the rest. An error when it cannot even start.
    fn open_capture(&mut self, id: CaptureId, spec: &CaptureSpec) -> Result<(), String>;
    /// Ends a capture, one still asking the person too.
    fn drop_capture(&mut self, id: CaptureId);

    /// Builds a source (`video::share_source`, then `Source::set_degrade`) off the task;
    /// `ShareInput::Source` tells when it is there.
    fn build_source(&mut self, id: SourceId, plan: &SourcePlan);
    /// Lets go of a source built, or being built, that no engine was given.
    fn drop_source(&mut self, id: SourceId);

    /// `pylon_media::open_in_call` with one layer. Its events come as `ShareInput::Engine`.
    fn open_engine(&mut self, id: SenderId, params: OpenParams) -> Result<Opened, String>;
    /// `Engine::start` with a source that is built.
    fn start(&mut self, id: SenderId, source: SourceId) -> Result<(), String>;
    fn replace_source(&mut self, id: SenderId, source: SourceId) -> Result<(), String>;
    /// The RTP parameters of the stream in `codec`.
    fn set_codec(&mut self, id: SenderId, codec: VideoCodec) -> Result<Value, String>;
    fn start_stream(&mut self, id: SenderId) -> Result<(), String>;
    fn set_key(&mut self, id: SenderId, key: &SendingKey) -> Result<(), String>;
    /// `Engine::set_share_cap`: what the share may send now, the most it is ever to send, and
    /// whether it is all the video that is sent.
    fn set_cap(
        &mut self,
        id: SenderId,
        bps: u64,
        limit_bps: u64,
        alone: bool,
    ) -> Result<(), String>;
    fn set_paused(&mut self, id: SenderId, paused: bool) -> Result<(), String>;
    fn request_key_frame(&mut self, id: SenderId) -> Result<(), String>;
    /// `Engine::restart_ice` within `ICE_RESTART_LIMIT`.
    fn restart_ice(&mut self, id: SenderId, ice_parameters: &Value) -> Result<(), String>;
    /// The RTP parameters of the sound.
    fn add_audio(&mut self, id: SenderId, params: AudioParams) -> Result<Value, String>;
    /// `Engine::start_audio` with the tone or the capture of `sound`.
    fn start_audio(&mut self, id: SenderId, sound: &SoundMode) -> Result<(), String>;
    fn end_audio(&mut self, id: SenderId) -> Result<(), String>;
    /// Closes an engine off the task, since that waits for its threads; `ShareInput::EngineClosed`
    /// tells when it is done.
    fn close_engine(&mut self, id: SenderId);
}

/// The call's encryption, as far as an engine of ours needs it.
pub trait ShareKeys {
    /// A key id of its own, with the sending key and a first counter.
    fn register(&mut self) -> Result<EngineKey, EngineKeyError>;
    fn release(&mut self, engine: EngineId);
}

impl ShareKeys for Call {
    fn register(&mut self) -> Result<EngineKey, EngineKeyError> {
        self.register_engine()
    }

    fn release(&mut self, engine: EngineId) {
        self.release_engine(engine);
    }
}
