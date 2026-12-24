use serde::{Deserialize, Serialize};

/// The `limits` of `GET /server`, as far as the client checks them before it sends. `None`: the
/// server named no such limit, and nothing is checked here. Characters are Unicode code points.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerLimits {
    /// The text of one message.
    pub message_content_chars: Option<usize>,
    /// One file.
    pub attachment_bytes: Option<u64>,
    /// Files on one message.
    pub attachments_per_message: Option<usize>,
    /// All files of one message together.
    pub message_upload_bytes: Option<u64>,
    /// The name of one file.
    pub attachment_filename_chars: Option<usize>,
    /// The alt text of one file.
    pub attachment_description_chars: Option<usize>,
    /// An avatar's image, before it is encoded as a `data:` URL.
    pub image_bytes: Option<u64>,
    /// The text beside our status.
    pub status_message_chars: Option<usize>,
    /// The About me.
    pub about_chars: Option<usize>,
    /// The question of a poll.
    pub poll_question_chars: Option<usize>,
    /// One option of a poll.
    pub poll_answer_chars: Option<usize>,
    /// The fewest options a poll is made with.
    pub poll_min_answers: Option<usize>,
    /// The most options of a poll, the added ones too.
    pub poll_max_answers: Option<usize>,
    /// The shortest a poll stays open.
    pub poll_min_duration_ms: Option<u64>,
    /// The longest a poll stays open.
    pub poll_max_duration_ms: Option<u64>,
    /// A channel's name.
    pub channel_name_chars: Option<usize>,
    /// A channel's description.
    pub channel_description_chars: Option<usize>,
}

/// Who may register: the `registration` of `GET /server`. A spelling this client does not know
/// reads as `Open`; a registration that needs an invite is then refused with `invite_required`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationMode {
    /// Only with an invite code.
    Invite,
    /// Anybody.
    #[default]
    #[serde(other)]
    Open,
}

/// What a server says about itself to somebody who is not signed in (`GET /server`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerProbe {
    /// The host that was asked, as it was given.
    pub host: String,
    /// The name its admin gave it. `None` when it has none.
    pub name: Option<String>,
    /// Whether a new account needs an invite.
    pub registration: RegistrationMode,
    /// What it will take from us once we are signed in.
    pub limits: ServerLimits,
}

/// A saved server and the account on it. The password is not here: it is kept by the system's
/// credential store, under this bookmark's id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    /// Made when the bookmark is; never changes.
    pub id: String,
    /// The user's own name for the server.
    pub nickname: String,
    /// Host name with an optional port, without a scheme.
    pub host: String,
    /// The login name, not the display name.
    pub username: String,
}
