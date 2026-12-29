//! Our own status and status message as the menu shows and checks them.

use pylon_call_api::Presence;

/// The longest status message, in code points, when the server names no other.
pub const STATUS_MESSAGE_MAX: usize = 128;
/// Said when a status is chosen without a connection.
pub const NOT_CONNECTED_PRESENCE: &str = "Not connected — presence not updated";

/// A status by name. Offline is "Invisible" on our own row, since we are connected.
pub fn status_label(status: Presence, own: bool) -> &'static str {
    match status {
        Presence::Online => "Online",
        Presence::Away => "Away",
        Presence::DoNotDisturb => "Do Not Disturb",
        Presence::Offline if own => "Invisible",
        Presence::Offline => "Offline",
    }
}

/// A status message as it is sent: trimmed, not blank, not too long. `None` clears it and is
/// always allowed.
pub fn check_status_message(
    message: Option<&str>,
    limit: Option<usize>,
) -> Result<Option<String>, String> {
    let Some(message) = message.map(str::trim) else {
        return Ok(None);
    };
    if message.is_empty() {
        return Err("Status message cannot be blank".to_owned());
    }
    let max = limit.unwrap_or(STATUS_MESSAGE_MAX);
    if message.chars().count() > max {
        return Err(format!("Status message is limited to {max} characters"));
    }
    Ok(Some(message.to_owned()))
}
