// What the member hands back to its caller. Every type that holds a key prints without it.

use std::{fmt, time::Instant};

use pylon_voice_signal::GroupRequest;

/// The length of a frame key.
pub const KEY_LEN: usize = pylon_e2ee::key::KEY_LEN;

/// The time of an input, from the caller's clocks: `at` for the member's timers, `unix_secs` for
/// the lifetime of the key packages and groups it makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    pub at: Instant,
    pub unix_secs: u64,
}

impl Now {
    pub fn new(at: Instant, unix_secs: u64) -> Self {
        Self { at, unix_secs }
    }
}

/// The key this client's frames are sealed with, in the shape `pylon_media::Engine::set_key` and
/// `E2eeParams` take: the frame format id, the trailer's epoch byte (the low 8 bits of the epoch)
/// and this client's own sender key of that epoch.
#[derive(Clone, PartialEq, Eq)]
pub struct SendingKey {
    pub format: u8,
    pub epoch: u8,
    pub key: [u8; KEY_LEN],
}

impl fmt::Debug for SendingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendingKey")
            .field("format", &self.format)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// One sender's key of one epoch, in the shape `pylon_media::RecvSession::set_key` takes.
#[derive(Clone, PartialEq, Eq)]
pub struct ReceiveKey {
    /// The sender's client id.
    pub sender: u64,
    pub format: u8,
    /// The trailer's epoch byte.
    pub epoch: u8,
    pub key: [u8; KEY_LEN],
}

impl fmt::Debug for ReceiveKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceiveKey")
            .field("sender", &self.sender)
            .field("format", &self.format)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// Why encryption for the call was given up. The call can't go on without it: E2EE is mandatory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FatalReason {
    /// The node's group parameters name a ciphersuite or frame format this build can't speak, or
    /// the channel snapshot has none: this client needs an update.
    UpdateRequired,
    /// Joins failed `MAX_FAILED_JOINS` times in a row.
    E2eeFailed,
}

impl FatalReason {
    /// The worker's name for it.
    pub fn as_str(self) -> &'static str {
        match self {
            FatalReason::UpdateRequired => "update-required",
            FatalReason::E2eeFailed => "e2ee-failed",
        }
    }
}

impl fmt::Display for FatalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A fatal failure and what led to it, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fatal {
    pub reason: FatalReason,
    pub detail: String,
}

/// What the caller has to do, in the order the member decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Send `{ "Group": request }` on the voice socket, with a Sync behind it so a refusal can be
    /// told apart (`E2eeMember::request_failed`).
    Request(GroupRequest),
    /// This client's sending key changed, or (`None`) it sends under no key now. Every native
    /// encoder takes it (`Engine::set_key`) and keeps its kid.
    SendingKey(Option<SendingKey>),
    /// Install a sender's key of an epoch for receiving (`RecvSession::set_key`).
    SetKey(ReceiveKey),
    /// Forget a sender's key of an epoch (`RecvSession::remove_key`).
    RemoveKey { sender: u64, epoch: u8 },
    /// Frames are sealed under a new key: the video encoders should send a keyframe now rather
    /// than wait for a receiver to ask.
    SendKeyFrames,
    /// Whether video sinks may run: false between joining a channel and the first `Execute` that
    /// includes this client, so the first keyframe a sink asks for is one it can decrypt.
    MediaReady(bool),
    /// Encryption for the call is given up. The call has to end.
    Fatal(Fatal),
}

/// A native encoder registered with `E2eeMember::register_engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EngineId(pub u64);

/// What a native encoder seals this client's frames with: the sending key, a kid of its own and
/// a random first counter. `kid` and `counter` are `E2eeParams`'s.
#[derive(Clone, PartialEq, Eq)]
pub struct EngineKey {
    pub engine: EngineId,
    pub kid: u8,
    pub counter: u32,
    pub key: SendingKey,
}

impl fmt::Debug for EngineKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineKey")
            .field("engine", &self.engine)
            .field("kid", &self.kid)
            .field("counter", &self.counter)
            .field("key", &self.key)
            .finish()
    }
}

/// Why a native encoder got no key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKeyError {
    /// This client sends under no key now.
    NotSending,
    /// Every engine kid is used under the current key.
    NoKid,
}

impl EngineKeyError {
    /// The worker's name for it.
    pub fn as_str(self) -> &'static str {
        match self {
            EngineKeyError::NotSending => "not-sending",
            EngineKeyError::NoKid => "no-kid",
        }
    }
}

impl fmt::Display for EngineKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for EngineKeyError {}
