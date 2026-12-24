//! The rows a chat draws, made from its loaded messages: the channel's beginning or the state of
//! a load at either end, day lines, the "New" line, and each message with what is to be known to
//! draw it. Plain data and pure functions: the time, the zone and the channel's name come in as
//! arguments, and people stay ids until they are drawn.
//!
//! [`ChatRows`] remembers the list each panel was last given and says what changed since, so that
//! a virtualised list keeps the heights it measured and its place.

mod build;
mod change;
mod line;
mod poll;
pub(crate) mod time;

#[cfg(test)]
mod tests;

pub use build::{
    Beginning, EdgeState, EmojiSize, GROUP_WINDOW_MS, Header, MessageBody, MessageRow, Original,
    ReplyRow, Row, RowContent, RowId, build_rows,
};
pub use change::{Changed, ChatRows, Edit, RowsChange, Splice, diff_rows};
pub use line::{Line, LinePart};
pub use poll::{AddedBy, POLL_PICTURES_MAX, PollOptionRow, PollRow};
pub use time::HourFormat;

use jiff::tz::TimeZone;

/// The channel as its rows name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelHead<'a> {
    /// As the title shows it; a DM's is the name of whoever is on the other side.
    pub name: &'a str,
    /// The channel's icon, or the partner's avatar in a DM of two.
    pub icon: Option<&'a str>,
    /// A DM, of two or a group.
    pub direct: bool,
}

/// What the rows depend on besides the messages.
#[derive(Debug, Clone, Copy)]
pub struct RowContext<'a> {
    pub channel: ChannelHead<'a>,
    /// Unix milliseconds. Only the local day it falls on matters.
    pub now_ms: u64,
    pub zone: &'a TimeZone,
    pub hours: HourFormat,
    /// Every message with its own header, nothing grouped.
    pub compact: bool,
}
