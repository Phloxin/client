//! What the activities are made of, without I/O: the server's types (`types`), the list of open
//! rooms (`rooms`), what a chat card shows (`cards`), the room session's framing (`frames`), the
//! checks on YouTube videos (`youtube`), the REST calls as a trait (`rest`), and the seam between a
//! room and whatever draws it (`surface`).

pub mod cards;
pub mod frames;
pub mod rest;
pub mod rooms;
pub mod surface;
pub mod types;
pub mod youtube;

pub use rest::*;
pub use surface::*;
pub use types::*;
