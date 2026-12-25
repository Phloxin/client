//! What passes between the chat core and the interface of a client: the commands the interface
//! gives (`ChatCommand`), the events the core answers with (`ChatEvent`), and the data both carry.
//! Types and one trait only. Who and what exists on the server (channels, clients, their names,
//! avatars and presence status, voice) comes from the call core's directory and is not repeated
//! here: this crate names channels and clients by id.

mod activity;
mod command;
mod error;
mod event;
mod files;
mod message;
mod notification;
mod poll;
mod profile;
mod roster;
mod secret;
mod server;

use std::{io, pin::Pin, sync::Arc};

use pylon_activities_api::{
    ActivityCatalogItem, OpenRoomResponse, RoomTicket, youtube::described_from,
};

pub use activity::*;
pub use command::*;
pub use error::*;
pub use event::*;
pub use files::*;
pub use message::*;
pub use notification::*;
pub use poll::*;
pub use profile::*;
pub use pylon_voice_signal::Snowflake;
pub use roster::*;
pub use secret::*;
pub use server::*;

/// A channel or a DM.
pub type ChannelId = Snowflake;
/// A member of the server: an account, not one of its devices.
pub type ClientId = Snowflake;
/// A message's id. Ids only grow, so the larger number is the newer message. `Snowflake`'s own
/// order is the order of its text, which puts "9" after "10": compare `as_u64()` for age.
pub type MessageId = Snowflake;
/// A file on a message.
pub type FileId = Snowflake;

/// Which sign-in something belongs to: the call core's session epoch. Every new session has a
/// higher one than all before it in this process, and none is used twice.
///
/// The live epoch is that of the last `ChatEvent::SessionOpened`, until its `SessionClosed`. An
/// event of any other epoch belongs to a session that is over and is to be dropped, except those of
/// `NO_SESSION`, which always count.
pub type Epoch = u64;

/// The epoch of what belongs to no session: asking a server about itself, registering, and
/// setting a new password with a reset code.
pub const NO_SESSION: Epoch = 0;

/// What the interface holds of the core. `send` never blocks; after the core ended it does
/// nothing. A command whose epoch is not the live session's is dropped without an answer, apart
/// from the three that need no session.
pub trait ChatCore: Send + Sync + 'static {
    /// Gives a command for the session `epoch`.
    fn send(&self, epoch: Epoch, command: ChatCommand);

    /// Opens a file of the server, `url` being server-relative, to be read in parts in the session
    /// `epoch`. Nothing is asked of the server until it is read. A core that does not override this
    /// gives a file whose every read fails.
    fn open_file(&self, epoch: Epoch, url: String) -> Arc<dyn FileParts> {
        let _ = (epoch, url);
        Arc::new(Unreadable)
    }

    /// The activity requests, made in the session `epoch`. A request goes out when it is made, not
    /// when its answer is waited for, and dropping the answer does not take it back. It fails when
    /// the session is not live or ends first. A core that does not override this answers none.
    fn activities(&self, epoch: Epoch) -> Arc<dyn ActivityRest> {
        let _ = epoch;
        Arc::new(NoActivities)
    }

    /// Asks YouTube for a video's title and whether it can be played here, with nothing of our
    /// session. Without an answer in 5 seconds the video counts as playable and has no title. A
    /// core that does not override this has no answer.
    fn describe_video(&self, epoch: Epoch, video_id: &str) -> VideoLookup {
        let _ = (epoch, video_id);
        Box::pin(async { described_from(None, None) })
    }
}

/// The answer of `ChatCore::describe_video`, once it is there.
pub type VideoLookup = Pin<Box<dyn Future<Output = Described> + Send>>;

/// The activities of a core that has none.
struct NoActivities;

impl NoActivities {
    fn answer<T>() -> RestFuture<T> {
        Box::pin(async {
            Err(RestError {
                code: None,
                status: None,
                message: "activities are not available".into(),
            })
        })
    }
}

impl ActivityRest for NoActivities {
    fn list_activities(&self) -> RestFuture<Vec<ActivityCatalogItem>> {
        Self::answer()
    }

    fn open_room(&self, _: &ChannelId, _: &str) -> RestFuture<OpenRoomResponse> {
        Self::answer()
    }

    fn room_ticket(&self, _: &RoomId) -> RestFuture<RoomTicket> {
        Self::answer()
    }

    fn end_room(&self, _: &RoomId) -> RestFuture<()> {
        Self::answer()
    }
}

/// The file of a core that reads none.
struct Unreadable;

impl FileParts for Unreadable {
    fn read_at(&self, _at: u64, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    fn len(&self) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    fn close(&self) {}
}

/// How the core speaks, with the epoch the event belongs to. Called from the core's threads; must
/// return at once. The first event of a session's epoch is `SessionOpened` and the last is
/// `SessionClosed`; events of `NO_SESSION` come at any time, between sessions and during one.
pub type ChatEventSink = Arc<dyn Fn(Epoch, ChatEvent) + Send + Sync>;
