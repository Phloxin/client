//! What passes between the call core and the interface of a call client: the commands the
//! interface gives (`ClientCommand`), the events the core answers with (`ClientEvent`), the state
//! the interface draws from, and the data of `settings.json`. Types and traits only.

mod command;
mod event;
mod keys;
mod settings;
mod share;

use std::{fmt, sync::Arc};

pub use command::*;
pub use event::*;
pub use keys::*;
pub use pylon_video_output::SinkId;
pub use pylon_voice_signal::{Snowflake, StreamKey};
pub use settings::*;
pub use share::*;

pub type ClientId = Snowflake;
pub type ChannelId = Snowflake;

/// What the interface holds of the core. `send` never blocks; after the core ended it does
/// nothing.
pub trait ClientCore: Send + Sync + 'static {
    fn send(&self, command: ClientCommand);
}

/// How the core speaks. Called from the core's threads; must return at once.
pub type EventSink = Arc<dyn Fn(ClientEvent) + Send + Sync>;

/// A password or token. `Debug` prints "[redacted]"; no `Serialize`.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}
