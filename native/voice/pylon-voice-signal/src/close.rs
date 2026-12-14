// Close codes: the server's numbers (crates/utils/src/close_code.rs, `utils::CloseCode`), shared
// by the backend's /ws and the voice node's /voice, and what each means on the socket it came on.
// The two sockets give some numbers different meanings and call for different actions, so a close
// is classified with its socket. Callers act on the action.
//
// The voice node (crates/pylon-voice/src/signal.rs) holds a session for a resume only when its
// socket drops without a close; every close it sends with a code ends the session, so a Resume
// after one can only be refused. At Identify it closes with: 4000 for a protocol version it no
// longer speaks; 4001 for a first frame it can't read; 4002 when no first frame came within its
// 30 s; 4003 for a ticket or resume it refuses; 4008 when the backend no longer has the client in
// voice; 4010 when it failed to start or resume the session. Later: 1001 when its media server
// closed the session; 4001 for a frame it can't read; 4004 when another socket resumed the
// session or a newer one replaced it; 4006 kicked; 4008 when we left voice or were moved off it;
// 4009 when the call's E2EE failed; 4010 for a failure of its own; 4011 for more messages or
// bytes a second than it takes. It never sends 4005 (a silent peer is dropped without a close)
// or 4007.

/// Which socket a close came on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Socket {
    /// The backend's event socket, /ws.
    Events,
    /// The voice node's socket, /voice.
    Voice,
}

/// The server's close codes, as each socket means them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseCode {
    ServerShutdown,
    UpdateRequired,
    InvalidPayload,
    /// 4002 on the event socket.
    AuthFailed,
    /// 4002 on the voice socket: no first frame within the node's 30 s. The node names it
    /// AuthFailed, but nothing was authenticated: the socket was too slow to identify.
    IdentifyTimeout,
    TicketRejected,
    Replaced,
    HeartbeatTimeout,
    Kicked,
    Banned,
    VoiceEnded,
    E2eeFailed,
    InternalError,
    RateLimited,
}

impl CloseCode {
    pub const ALL: [CloseCode; 14] = [
        CloseCode::ServerShutdown,
        CloseCode::UpdateRequired,
        CloseCode::InvalidPayload,
        CloseCode::AuthFailed,
        CloseCode::IdentifyTimeout,
        CloseCode::TicketRejected,
        CloseCode::Replaced,
        CloseCode::HeartbeatTimeout,
        CloseCode::Kicked,
        CloseCode::Banned,
        CloseCode::VoiceEnded,
        CloseCode::E2eeFailed,
        CloseCode::InternalError,
        CloseCode::RateLimited,
    ];

    pub const fn code(self) -> u16 {
        match self {
            CloseCode::ServerShutdown => 1001,
            CloseCode::UpdateRequired => 4000,
            CloseCode::InvalidPayload => 4001,
            CloseCode::AuthFailed | CloseCode::IdentifyTimeout => 4002,
            CloseCode::TicketRejected => 4003,
            CloseCode::Replaced => 4004,
            CloseCode::HeartbeatTimeout => 4005,
            CloseCode::Kicked => 4006,
            CloseCode::Banned => 4007,
            CloseCode::VoiceEnded => 4008,
            CloseCode::E2eeFailed => 4009,
            CloseCode::InternalError => 4010,
            CloseCode::RateLimited => 4011,
        }
    }

    /// Whether the code can mean this on `socket`.
    const fn on(self, socket: Socket) -> bool {
        match self {
            CloseCode::AuthFailed => matches!(socket, Socket::Events),
            CloseCode::IdentifyTimeout => matches!(socket, Socket::Voice),
            _ => true,
        }
    }

    /// What the number `code` means on `socket`.
    pub fn from_code(socket: Socket, code: u16) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|close| close.code() == code && close.on(socket))
    }

    pub const fn name(self) -> &'static str {
        match self {
            CloseCode::ServerShutdown => "ServerShutdown",
            CloseCode::UpdateRequired => "UpdateRequired",
            CloseCode::InvalidPayload => "InvalidPayload",
            CloseCode::AuthFailed => "AuthFailed",
            CloseCode::IdentifyTimeout => "IdentifyTimeout",
            CloseCode::TicketRejected => "TicketRejected",
            CloseCode::Replaced => "Replaced",
            CloseCode::HeartbeatTimeout => "HeartbeatTimeout",
            CloseCode::Kicked => "Kicked",
            CloseCode::Banned => "Banned",
            CloseCode::VoiceEnded => "VoiceEnded",
            CloseCode::E2eeFailed => "E2eeFailed",
            CloseCode::InternalError => "InternalError",
            CloseCode::RateLimited => "RateLimited",
        }
    }

    /// What the close asks of the client on `socket`.
    ///
    /// On the voice socket every coded close ends the session (the node holds one for a resume
    /// only when its socket drops without a close), so a Resume after one could only be refused:
    /// every code the node sends there asks for a new session or for none.
    pub const fn action(self, socket: Socket) -> CloseAction {
        match (self, socket) {
            (
                CloseCode::ServerShutdown
                | CloseCode::HeartbeatTimeout
                | CloseCode::RateLimited
                | CloseCode::InternalError,
                Socket::Events,
            ) => CloseAction::Resume,
            // The node's media server closed the session.
            (CloseCode::ServerShutdown, Socket::Voice)
            // Too many messages or bytes a second: the node ended the session. The new one
            // comes after the reconnect's backoff.
            | (CloseCode::RateLimited, Socket::Voice)
            // The node keeps no session it failed: at Identify there is none to resume, and
            // later the close ended it.
            | (CloseCode::InternalError, Socket::Voice)
            // Not sent on the voice socket: a silent peer is dropped without a close, and its
            // session held for a resume. Were it sent, the session would be over.
            | (CloseCode::HeartbeatTimeout, Socket::Voice) => CloseAction::Fresh,
            (CloseCode::UpdateRequired, _) => CloseAction::Update,
            // A first frame the node could not read or did not get in time, a refused ticket or
            // resume, the node's E2EE failing: a new ticket, then Identify.
            (
                CloseCode::InvalidPayload
                | CloseCode::IdentifyTimeout
                | CloseCode::TicketRejected
                | CloseCode::E2eeFailed,
                _,
            ) => CloseAction::Fresh,
            (CloseCode::AuthFailed, _) => CloseAction::Reauth,
            // Another connection took over, or a moderator acted: never come back on our own.
            // Banned is not sent on the voice socket; were it sent, stopping would be right.
            (CloseCode::Replaced | CloseCode::Kicked | CloseCode::Banned, _) => CloseAction::Stop,
            // At Identify: the backend no longer has us in voice. Later: we left voice or were
            // moved off this node.
            (CloseCode::VoiceEnded, _) => CloseAction::IfInVoice,
        }
    }

    /// The client's own words for it.
    pub const fn reason(self) -> &'static str {
        match self {
            CloseCode::ServerShutdown => "server shutting down",
            CloseCode::UpdateRequired => "update required",
            CloseCode::InvalidPayload => "server could not read a frame",
            CloseCode::AuthFailed => "authentication failed",
            CloseCode::IdentifyTimeout => "no first frame within the voice node's 30 s",
            CloseCode::TicketRejected => "voice ticket rejected",
            CloseCode::Replaced => "replaced by a newer connection",
            CloseCode::HeartbeatTimeout => "heartbeat timeout",
            CloseCode::Kicked => "kicked",
            CloseCode::Banned => "banned",
            CloseCode::VoiceEnded => "voice session ended",
            CloseCode::E2eeFailed => "voice encryption failed",
            CloseCode::InternalError => "server error",
            CloseCode::RateLimited => "rate limited",
        }
    }
}

/// What a close asks of the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseAction {
    /// Reconnect with backoff and pick up where we were: /ws resumes its event stream, /voice
    /// sends Resume.
    Resume,
    /// Reconnect without resuming. On /voice: a new ticket (op 14), then Identify.
    Fresh,
    /// /ws: refresh the access token and reconnect; log in again if that fails.
    Reauth,
    /// /voice: we left voice or were moved off this node. A new ticket only if we're still in a
    /// voice channel.
    IfInVoice,
    /// Don't reconnect on our own.
    Stop,
    /// Stop and ask for an update.
    Update,
}

/// What a close means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseClass {
    /// `None` for a code not in the table.
    pub code: Option<CloseCode>,
    pub action: CloseAction,
    pub reason: &'static str,
}

/// Classifies a close on `socket`. Anything not in the table (no code, 1006, 1005, 1000) is a
/// dropped connection, which resumes.
pub fn classify_close(socket: Socket, code: Option<u16>) -> CloseClass {
    match code.and_then(|code| CloseCode::from_code(socket, code)) {
        Some(close) => CloseClass {
            code: Some(close),
            action: close.action(socket),
            reason: close.reason(),
        },
        None => CloseClass {
            code: None,
            action: CloseAction::Resume,
            reason: "connection lost",
        },
    }
}
