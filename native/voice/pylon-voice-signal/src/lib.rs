//! The voice socket's wire format, for a client of Pylon's voice node: the requests and server
//! messages, the id rules, the matcher that pairs answers and errors with requests, the channel
//! state kept from the server's snapshot and delta events, and the close code table. Also the
//! event socket ops that join a voice channel, get its ticket, and ask for and give back the grant
//! to watch a stream.
//!
//! No I/O and nothing async: callers own the sockets and the clock, and feed frames in.
//!
//! Server source of truth (server/backend): crates/pylon-voice/src/signal/proto/v1.rs (voice
//! socket messages), crates/pylon-voice/src/signal.rs and signal/socket.rs (handshake, frames,
//! close codes), crates/pylon-sfu/src/session.rs and session/{message,pending,id_space,object}.rs
//! (what answers what), crates/pylon-sfu/src/node/ids.rs (ids), src/events/socket.rs and
//! src/events/socket/ (the event socket). The JS counterpart is
//! src/renderer/src/lib/soup/protocol.js.

pub mod capabilities;
pub mod channel;
pub mod close;
pub mod codec;
pub mod events;
pub mod frame;
pub mod ids;
pub mod life;
pub mod matcher;
pub mod message;

pub use {
    capabilities::opus_receive_capabilities,
    channel::{Replacement, SnapshotDiff, Source, SpeakerDiff, VoiceChannelState},
    close::{CloseAction, CloseClass, CloseCode, Socket, classify_close},
    frame::{DecodeError, EventCursor, Frame, decode_event, decode_frame, decode_message},
    ids::{LocalId, NodeId, Snowflake, StreamKey},
    life::{Attempt, Loss, Next, Plan, Recovery, Resumable, Verdict},
    matcher::{
        Handled, MatcherError, Outcome, RequestMatcher, Settled, Ticket, VoiceProtocolError,
        VoiceRequestError,
    },
    message::{
        ChannelCodecs, ChannelSnapshot, ChannelSource, Create, Direction, ErrorCode, ErrorObject,
        GroupEvent, GroupParams, GroupRequest, RemoteTransportParameters, Request, RequestError,
        ServerMessage, SinkConfig, SinkLayers, SourceKind, SourceType, SpeakingFlags,
        TransportParameters, VideoCodec,
    },
};
