//! What passes between the chat core and the interface of a client: the commands the interface
//! gives (`ChatCommand`), the events the core answers with (`ChatEvent`), and the data both carry.
//! Types and one trait only. Who and what exists on the server (channels, clients, their names,
//! avatars and presence status, voice) comes from the call core's directory and is not repeated
//! here: this crate names channels and clients by id.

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

use std::{io, sync::Arc};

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
