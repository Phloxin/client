//! Naming the other participants of a DM, and which DM belongs to a person.

use pylon_call_api::{ChannelId, ChannelKind, ClientId, Directory};

pub use crate::call::{dm_display_name, dm_others, in_call_text};

/// The DM of just us and this person, if there is one.
pub fn dm_with(directory: &Directory, me: &ClientId, person: &ClientId) -> Option<ChannelId> {
    directory
        .channels
        .iter()
        .find(|channel| {
            channel.kind == ChannelKind::Direct && dm_others(channel, Some(me)) == [person]
        })
        .map(|channel| channel.id.clone())
}
