//! What the client (`pylon-web-host`) and its web helper (`pylon-web-helper`) share: the control
//! channel (`channel`), what is said on it (`messages`, `input`), and the memory pictures
//! (`pictures`) and sound (`sound`) cross in, which has no name and goes over the channel as a
//! handle (`memory`).
//!
//! The helper runs a browser engine on other people's pages, so the client believes nothing it
//! says without a check: every size and index that comes from there is checked before it is used,
//! and shared memory is only ever copied out of.

pub mod channel;
pub mod clock;
pub mod input;
pub mod memory;
pub mod messages;
pub mod pictures;
pub mod sound;

pub use channel::{ChildEnd, HostEnd, Packet, Receiver, Sender, pair};
pub use input::*;
pub use memory::SharedMemory;
pub use messages::*;
