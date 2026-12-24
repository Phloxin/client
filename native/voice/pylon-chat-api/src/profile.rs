use serde::{Deserialize, Serialize};

/// A status we can choose for ourselves, as op 6 spells it. What others and we ourselves are shown
/// as comes from the call core's directory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceKind {
    /// Here.
    Online,
    /// Here, but not at the computer.
    Away,
    /// Here, and not to be notified.
    DoNotDisturb,
    /// Shown as offline to everybody while connected ("Invisible" in our own menu).
    #[default]
    Offline,
}

/// What a client's profile says beyond the name, avatar and status in the call core's directory.
/// It always comes whole and replaces the one before it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileExtra {
    /// The About me, as markdown.
    pub about: Option<String>,
    /// Kept and shown while the client is offline too.
    pub status_message: Option<String>,
    /// When the status message clears itself, in Unix milliseconds of the server's clock.
    pub status_expires_at_ms: Option<u64>,
    /// When the client was last visibly online, in Unix milliseconds of the server's clock. Only
    /// while it reads as offline, and only if it was ever seen.
    pub last_seen_ms: Option<u64>,
    /// The build the client is connected with, such as "0.1.9 (Linux)". `None` while it reads as
    /// offline or named none (the server then writes "unknown").
    pub version: Option<String>,
    /// `desktop`, `mobile` or `web`. `None` when the server does not know.
    pub device: Option<String>,
}
