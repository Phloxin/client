//! The seam between an activity room and whatever draws it: a web bundle or a view of the
//! interface's own. Nothing here knows which.

use std::{collections::BTreeMap, fmt, sync::Arc};

use serde_json::Value;

use crate::types::{ActivityRoom, ClientId, RoomId};

/// One view attached to a room. Unique within the room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateKind {
    /// Replaces everything held.
    Snapshot,
    /// Applies on top of what came before it.
    Delta,
}

/// A frame of the activity's state. The payload is the activity's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateFrame {
    pub kind: StateKind,
    /// Only rises for one client, but can skip numbers.
    pub generation: u32,
    pub payload: Arc<[u8]>,
}

/// What became of an action, under the id its view gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionReply {
    /// Applied once the state has reached `generation`. Replies and state have no order between
    /// them.
    Ok { id: u32, generation: u32 },
    /// `reason` is the activity's or the server's code, or `not_connected` when the session went
    /// before the answer.
    Rejected { id: u32, reason: String },
}

/// What became of the attempt to send an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionSendResult {
    /// An `ActionReply` follows.
    Sent,
    NotConnected,
    /// Over what the server takes in one frame.
    TooLarge,
    /// The data does not serialize.
    Invalid,
}

impl ActionSendResult {
    /// As the reason of a rejection.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::NotConnected => "not_connected",
            Self::TooLarge => "too_large",
            Self::Invalid => "invalid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomStatus {
    /// Until the room is first joined.
    Connecting,
    Joined,
    /// The session dropped and is being opened again.
    Reconnecting,
    /// The room is over; `RoomControllerState::close_reason` may say why.
    Closed,
    /// It cannot be joined at all; `RoomControllerState::failure` says why.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomFailure {
    /// The server has no room endpoint a client can reach.
    NoEndpoint,
}

/// A room as this client is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomControllerState {
    /// As the room list has it, or as it was when it was last listed.
    pub room: ActivityRoom,
    pub status: RoomStatus,
    /// This client's id. None until the first join, as `creator`.
    pub you: Option<ClientId>,
    pub creator: Option<ClientId>,
    pub clients: Vec<ClientId>,
    /// What to add to this machine's clock to get the server's.
    pub clock_offset_ms: i64,
    /// The server's reason (`empty`, `forced`, `shutdown`, ...). None while the room is open, and
    /// when no reason came.
    pub close_reason: Option<String>,
    pub failure: Option<RoomFailure>,
    /// Whether leaving now would cost a round, as the view last said.
    pub busy: bool,
    pub joined_once: bool,
}

/// What a view hears from its room. Calls come one at a time, in order, from any thread, and must
/// return at once. A call may use the room again. A view whose call panics is detached.
pub trait RoomViewSink: Send + Sync {
    fn on_state(&self, _frame: StateFrame) {}
    /// Lossy data the next one replaces.
    fn on_volatile(&self, _payload: &[u8]) {}
    /// Only for the actions this view sent.
    fn on_reply(&self, _reply: ActionReply) {}
    /// Every change of the room's state.
    fn on_status(&self, _state: RoomControllerState) {}
}

/// A view's place in a room. Dropping it detaches the view, as `detach` does.
pub struct RoomAttachment {
    view_id: ViewId,
    detach: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl RoomAttachment {
    pub fn new(view_id: ViewId, detach: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self {
            view_id,
            detach: Some(Box::new(detach)),
        }
    }

    pub fn view_id(&self) -> ViewId {
        self.view_id
    }

    /// The view hears nothing more, not even the replies to what it sent: it is not called again
    /// once this has returned. If it is in a call on another thread, this waits for that call to
    /// end, so the caller must hold nothing the call may need. From inside a call of the view's
    /// own this returns at once, and that call is its last. It returns at once too when the view's
    /// call is itself waiting, in a detach, for a call this thread is in: two views that detach
    /// each other at the same moment do not hang.
    pub fn detach(self) {}
}

impl Drop for RoomAttachment {
    fn drop(&mut self) {
        if let Some(detach) = self.detach.take() {
            detach();
        }
    }
}

impl fmt::Debug for RoomAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RoomAttachment")
            .field(&self.view_id)
            .finish()
    }
}

/// A room this client is in, as its views use it. No call blocks; detaching a view may wait, as
/// `RoomAttachment::detach` says.
pub trait RoomConnection: Send + Sync {
    fn room_id(&self) -> &RoomId;
    fn activity_id(&self) -> &str;
    fn state_snapshot(&self) -> RoomControllerState;
    /// The last snapshot and every delta after it.
    fn state_log(&self) -> Vec<StateFrame>;
    /// Adds a view. It is given the room's state and then every frame of the state log, and from
    /// there on what is new, with nothing lost or repeated between. A view that cannot take frames
    /// yet attaches once it can.
    fn attach(&self, sink: Box<dyn RoomViewSink>) -> RoomAttachment;
    /// `ui_id` is the view's own; the reply comes back under it.
    fn send_action(&self, view_id: ViewId, ui_id: u32, data: Value) -> ActionSendResult;
    /// Sends lossy data. False when the room is not joined.
    fn send_input(&self, payload: Vec<u8>) -> bool;
    fn set_busy(&self, busy: bool);
}

/// What to do with a picture an activity made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportOp {
    /// To a file.
    Save,
    /// To the room's channel.
    Share,
}

/// The sounds an activity may ask for. The client plays its own, under the user's sound settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivitySound {
    Deal,
    Slide,
    Shuffle,
    Place,
}

/// What an activity view may ask of the client around it, however it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellRequest {
    SetFullscreen(bool),
    ExportPng {
        id: u32,
        op: ExportOp,
        name: String,
        data: Vec<u8>,
    },
    PlaySound(ActivitySound),
    OpenExternalUrl(String),
    /// Whether the view is playing something that can be heard.
    AudibleChanged(bool),
}

/// The theme an activity is drawn with: CSS variable names (`--color-primary`) and their values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeVars(pub BTreeMap<String, String>);

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn an_attachment_detaches_once_whether_dropped_or_detached() {
        let detached = Arc::new(AtomicU32::new(0));
        let attachment = || {
            let detached = detached.clone();
            RoomAttachment::new(ViewId(3), move || {
                detached.fetch_add(1, Ordering::Relaxed);
            })
        };
        assert_eq!(attachment().view_id(), ViewId(3));
        assert_eq!(detached.load(Ordering::Relaxed), 1);
        attachment().detach();
        assert_eq!(detached.load(Ordering::Relaxed), 2);
    }
}
