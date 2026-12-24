use crate::ChannelId;

/// A desktop notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationSpec {
    /// What it is about, such as `dm:<channel>`, `mention:<channel>` or `call:<channel>`. A new one
    /// with the same key takes the place of the old one, and it is closed by its key.
    pub key: String,
    /// Plain text.
    pub title: String,
    /// Plain text. May be empty.
    pub body: String,
    /// What a click opens. `None`: a click only brings the window forward.
    pub target: Option<NotificationTarget>,
    /// Shown even while the window has focus: the test the user asks for in the settings.
    pub force: bool,
}

/// The chat a click on a notification opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationTarget {
    /// The host it came from. A click opens the channel only while we are connected to it.
    pub server: String,
    /// The channel or DM itself.
    pub channel_id: ChannelId,
    /// Whether it is a DM and not a channel of the server.
    pub is_dm: bool,
}
