//! A voice channel's end to end encryption, for a client without Electron: this client's member
//! of the channel's MLS group, as a state machine. The native counterpart of the Electron client's
//! E2EE worker (src/renderer/src/lib/e2ee/worker.js, its `engineKids.js`, and the e2ee hooks in
//! `index.js` and `soup/index.js`), built on pylon-e2ee's `client` feature as the worker's WASM is.
//!
//! No I/O, no threads, nothing async and no clock of its own. The caller feeds in:
//! - `join` with the channel snapshot's `GroupParams`, after a session's first snapshot or a
//!   channel move; `leave` when it leaves voice;
//! - every `GroupEvent` the node sends (`handle_event`), and the refusal of a `GroupRequest`
//!   (`request_failed`: an Error naming the session before the Sync behind the request);
//! - `detach` when the voice socket went down and the session waits to be resumed, `resume`
//!   when it was; `session_ended` when the session ended and a new one will `join`;
//! - `poll` at `deadline`, for the timers.
//!
//! Each of those returns `Output`s, in order: the group requests to send, this client's sending
//! key whenever it changes, the per-sender keys to install and retire for receiving, and a fatal
//! failure when encryption for the call has to be given up. Native encoders take a kid of their
//! own and the sending key with `register_engine`.
//!
//! Server source of truth (server/backend): crates/pylon-sfu/src/channel/group.rs and
//! group/state.rs (the node's state machine), crates/pylon-sfu/src/session.rs
//! (`handle_e2ee_request`, the key package budget), and pylon-e2ee's `mls::ds`.
//!
//! Keys never appear in `Debug` output or in logs.

mod keys;
mod kids;
mod member;
mod output;

pub use {
    kids::{ENGINE_KID_MAX, ENGINE_KID_MIN},
    member::{
        E2eeMember, JOIN_TIMEOUT, MAX_FAILED_JOINS, RATE_LIMIT_RETRY, RETIRE_AFTER, Status,
        StatusKind,
    },
    output::{
        EngineId, EngineKey, EngineKeyError, Fatal, FatalReason, KEY_LEN, Now, Output, ReceiveKey,
        SendingKey,
    },
};

/// Every frame format this build reads and writes, for `SetCapabilities.e2ee_formats`.
pub fn supported_formats() -> Vec<u8> {
    pylon_e2ee::Format::SUPPORTED
        .iter()
        .map(|format| *format as u8)
        .collect()
}
