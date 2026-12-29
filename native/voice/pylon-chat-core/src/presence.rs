//! Our own status, sent on the event socket.

use pylon_call_core::EventBusSender;
use pylon_chat_api::{ChatEvent, PresenceKind};
use pylon_voice_signal::events::{self, PresenceStatus};
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::debug;

use crate::session::Post;

/// What every nonce of the chat core begins with. The call core numbers its own differently, and
/// takes an op 0 without any for the answer to a request of its own.
pub(crate) const NONCE_PREFIX: &str = "p-";

pub(crate) struct PresenceChange {
    pub status: Option<PresenceKind>,
    pub status_message: Option<Option<String>>,
    pub clear_after_secs: Option<u64>,
}

/// Sends the changes one after the other, so that the last one asked for is the one that stays.
pub(crate) async fn run(
    bus: EventBusSender,
    mut changes: UnboundedReceiver<PresenceChange>,
    post: Post,
) {
    let mut number = 0u64;
    while let Some(change) = changes.recv().await {
        number += 1;
        let frame = events::update_presence(
            change.status.map(on_the_wire),
            change.status_message.as_ref().map(Option::as_deref),
            change.clear_after_secs,
            &format!("{NONCE_PREFIX}{number}"),
        );
        if let Err(error) = bus.send(frame).await {
            debug!(error, "a presence update was not sent");
            post.event(ChatEvent::PresenceFailed {
                message: "not connected to the server".into(),
            });
        }
    }
}

fn on_the_wire(kind: PresenceKind) -> PresenceStatus {
    match kind {
        PresenceKind::Online => PresenceStatus::Online,
        PresenceKind::Away => PresenceStatus::Away,
        PresenceKind::DoNotDisturb => PresenceStatus::DoNotDisturb,
        PresenceKind::Offline => PresenceStatus::Offline,
    }
}
