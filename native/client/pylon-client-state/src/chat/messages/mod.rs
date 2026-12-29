//! Each chat's messages as plain data and pure functions: the window of history held, the "New"
//! divider and the read acknowledgement, the read cursors and what is unread, typing, search over
//! what is loaded, and reactions. No I/O and no clock: the time comes in as an argument.
//!
//! [`ChatMessages`] puts the parts together.

mod cursor;
mod history;
mod model;
mod reactions;
mod search;
mod typing;
mod unread;
mod window;

#[cfg(test)]
mod tests;

pub use cursor::{Cursors, is_channel_unread, is_newer_id, newer_message_id, waiting_count};
pub use history::{CATCH_UP_ROUNDS, JumpMode, Landing, RETRY_DELAYS_MS};
pub use model::{ChatMessages, ChatNotice, ChatOutput, Divider, SearchView};
pub use reactions::{MAX_REACTION_NAMES, apply_reaction, needs_reactors, reaction_title};
pub use search::Search;
pub use typing::{TYPING_MS, Typing, typing_line};
pub use unread::{
    BottomPanels, Marker, MarkerPass, Markers, PanelId, ReadPass, ReadTracker, caught_up_chats,
    held_chats, next_markers, with_marker_seen, with_panel_at_bottom, without_marker,
};
pub use window::{
    AroundOptions, Edge, Feed, LoadKind, MAX_CHANNEL_ROWS, PAGE_SIZE, Window, is_full_page,
};
