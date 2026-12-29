//! The title, and where it is fixed the body, of each kind of desktop notification. An empty name stands
//! for one that is not known.

use crate::preview::clip_text;

/// The longest title a notification is given.
pub const TITLE_MAX: usize = 120;

pub const CONNECTION_LOST_TITLE: &str = "Connection lost";

fn or<'a>(name: &'a str, stand_in: &'a str) -> &'a str {
    if name.is_empty() { stand_in } else { name }
}

fn who(name: &str) -> &str {
    if crate::js::trim(name).is_empty() {
        "Someone"
    } else {
        name
    }
}

fn title(text: &str) -> String {
    clip_text(text, TITLE_MAX)
}

/// A direct message: the author, or `author in <group>` for a named group.
pub fn dm_title(author: &str, group: &str) -> String {
    if group.is_empty() {
        title(who(author))
    } else {
        title(&format!("{} in {group}", who(author)))
    }
}

/// A mention in a server channel.
pub fn mention_title(author: &str, channel: &str, everyone: bool) -> String {
    let whom = if everyone { "@everyone" } else { "you" };
    let place = if channel.is_empty() {
        "a channel".to_owned()
    } else {
        format!("#{channel}")
    };
    title(&format!("{} mentioned {whom} in {place}", who(author)))
}

pub fn poke_title(author: &str) -> String {
    title(&format!("{} poked you", who(author)))
}

/// An incoming direct call.
pub fn call_title(caller: &str) -> String {
    title(&format!("{} is calling you", who(caller)))
}

/// The body under [`call_title`]: the group's name, or `Direct call`.
pub fn call_body(group: &str) -> String {
    or(group, "Direct call").to_owned()
}

/// Kicked (`banned` false) or banned from the server.
pub fn removed_title(server: &str, banned: bool) -> String {
    let how = if banned { "banned" } else { "kicked" };
    title(&format!("You were {how} from {}", or(server, "the server")))
}

/// The body under [`CONNECTION_LOST_TITLE`].
pub fn connection_lost_body(server: &str) -> String {
    format!("Reconnecting to {}…", or(server, "the server"))
}

pub fn channel_join_title(name: &str, channel: &str) -> String {
    title(&format!(
        "{} joined {}",
        who(name),
        or(channel, "your channel")
    ))
}

pub fn stream_started_title(name: &str) -> String {
    title(&format!("{} started streaming", who(name)))
}

/// A server group given to us (`given` true) or taken away.
pub fn role_title(role: &str, given: bool) -> String {
    if given {
        title(&format!("You were given {}", or(role, "a server group")))
    } else {
        title(&format!(
            "{} was removed from you",
            or(role, "A server group")
        ))
    }
}
