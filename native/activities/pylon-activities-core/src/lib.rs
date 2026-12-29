//! The activity rooms this client is in: one WebTransport session per room (`transport`), the
//! controllers that keep them alive and feed their views (`session_store`), and adding a chat
//! video to a Watch Together room (`watch_together`).

pub mod session_store;
pub mod transport;
mod view_calls;
pub mod watch_together;
