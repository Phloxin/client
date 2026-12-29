use std::path::PathBuf;

use crate::{
    ChannelId, ClientId, FileFilter, FileId, GroupId, MessageId, Overwrite, OverwriteKind,
    PendingUpload, PollAsk, PollDraft, PresenceKind, RegistrationMode, RoleId, Secret, Snowflake,
};

/// What the interface asks of the core. A `req_id` is the interface's own number for a request; the
/// answer carries it back.
#[derive(Debug, Clone)]
pub enum ChatCommand {
    // These three need no session.
    /// Ask a server who it is, without an account. Answered by `ServerProbed`.
    ProbeServer { req_id: u64, host: String },
    /// Make an account. Answered by `AccountAuthReady` or `AccountAuthFailed`.
    Register {
        req_id: u64,
        host: String,
        username: String,
        password: Secret,
        invite: Option<String>,
    },
    /// Set a new password with the reset code an admin gave out. Answered by `AccountAuthReady` or
    /// `AccountAuthFailed`.
    RecoverPassword {
        req_id: u64,
        host: String,
        username: String,
        /// It sets a password by itself, so it is as secret as one.
        code: Secret,
        new_password: Secret,
    },

    // A channel's history, at most 50 messages at a time.
    /// The newest messages. Answered by `LatestPage`. Asked for again while an answer is on its way,
    /// it goes to the server again: the first answer may be older than the second request.
    LoadLatest { req_id: u64, channel: ChannelId },
    /// The messages just before one. Answered by `OlderPage`. Asked for again with the same `before`
    /// while the answer is on its way, it does not go to the server again: the one answer comes once
    /// under each `req_id`.
    LoadOlder {
        req_id: u64,
        channel: ChannelId,
        before: MessageId,
    },
    /// The messages just after one. Answered by `NewerPage`. Asked for again with the same `after`
    /// while the answer is on its way, it does not go to the server again: the one answer comes once
    /// under each `req_id`.
    LoadNewer {
        req_id: u64,
        channel: ChannelId,
        after: MessageId,
    },
    /// The messages on both sides of one, which itself may be deleted. Answered by `AroundPage`.
    /// Asked for again with the same `around` while the answer is on its way, it does not go to the
    /// server again: the one answer comes once under each `req_id`.
    LoadAround {
        req_id: u64,
        channel: ChannelId,
        around: MessageId,
    },

    /// Answered by any number of `UploadProgress` and then `SendDone` or `SendFailed`. The message
    /// itself comes to us as to everybody, with `MessageCreated`.
    SendMessage {
        req_id: u64,
        channel: ChannelId,
        /// As it goes on the wire, mentions as `<@id>`. May be empty when there are files.
        content: String,
        /// A message of the same channel. When it is gone by now, the send is refused.
        reply_to: Option<MessageId>,
        /// In the order they are shown.
        attachments: Vec<PendingUpload>,
    },
    /// Stop a `SendMessage` that is on its way. No `SendFailed` follows; `SendDone` still does when
    /// the server had the whole message already.
    CancelSend { req_id: u64 },
    /// Our own message's new text. `EditFailed` when refused; else the change comes with
    /// `MessageUpdated`.
    EditMessage {
        req_id: u64,
        channel: ChannelId,
        message: MessageId,
        content: String,
    },
    /// `DeleteFailed` when refused; else it goes with `MessageDeleted`.
    DeleteMessage {
        req_id: u64,
        channel: ChannelId,
        message: MessageId,
    },
    /// Add our reaction or take it away. `ReactionFailed` when refused; else it comes with
    /// `ReactionChanged`.
    ToggleReaction {
        channel: ChannelId,
        message: MessageId,
        emoji: String,
        add: bool,
    },
    /// The first 9 who reacted with an emoji, by id. Answered by `ReactorsLoaded`.
    FetchReactors {
        channel: ChannelId,
        message: MessageId,
        emoji: String,
        /// The reaction's count when this was asked, given back with the answer: when it has
        /// changed by then, the answer may name somebody who took the reaction back.
        expected_count: u32,
    },
    /// We have read the channel up to this message. `None` when it has no message left. Moves the
    /// cursor back as well as forward. Nothing says that it failed.
    AckRead {
        channel: ChannelId,
        last_message_id: Option<MessageId>,
    },
    /// Tell the channel that we are typing. Sent every time it is asked for. Nothing answers it.
    SendTyping { channel: ChannelId },

    /// Get or make the 1:1 DM with somebody. Answered by `DmOpened`.
    OpenDm { recipient: ClientId },
    /// Poke somebody in our 1:1 DM, which is made if there is none. Answered by `PokeResult`.
    Poke {
        client: ClientId,
        /// The note. Blank: none.
        content: String,
    },
    /// Op 6. A field that is `None` is left as it is. `PresenceFailed` when refused; else the change
    /// comes back like anybody's.
    SetPresence {
        status: Option<PresenceKind>,
        /// `Some(None)` clears it.
        status_message: Option<Option<String>>,
        /// From one minute to one week, and only with a new status message. `None` with a new
        /// message: it stays until it is changed.
        clear_after_secs: Option<u64>,
    },
    /// Our own profile. A field that is `None` is left as it is. `SelfPatchFailed` when refused;
    /// else the change comes back like anybody's.
    PatchSelf {
        /// The name others see, not the login name.
        nickname: Option<String>,
        /// `Some(None)` removes it.
        about: Option<Option<String>>,
        /// A `data:` URL with the image, or `Some(None)` to remove it.
        avatar: Option<Option<String>>,
    },
    /// Our other devices are signed out by it. Answered by `PasswordChanged`.
    ChangePassword {
        req_id: u64,
        current_password: Secret,
        new_password: Secret,
    },

    // At most 4 of these two fetches run at a time; the rest wait their turn.
    /// A whole file. Answered by `AttachmentBytes`.
    FetchAttachmentBytes {
        /// Server-relative, or an absolute `http` or `https` address: a picture of somebody else's
        /// server, such as a link preview's. That one is asked without our token or any cookie, is
        /// followed over at most 5 redirects, has to be an `image/*`, and is refused when it leads
        /// to a private, local or link-local address.
        url: String,
        /// A larger file is an error, not a part of it.
        max_bytes: usize,
    },
    /// The start of a file as text. Answered by `TextPreviewLoaded`.
    FetchTextPreview {
        file_id: FileId,
        /// Server-relative.
        url: String,
        max_bytes: usize,
    },
    /// Forget the fetches of this URL, waiting or running; nothing answers them. Whoever still
    /// wants the file asks again.
    CancelFetch { url: String },
    /// Save a file. Answered by `DownloadProgress` and then `DownloadFinished`.
    DownloadFile {
        req_id: u64,
        /// Server-relative.
        url: String,
        /// The file's own name, for what is said about it.
        filename: String,
        /// The path the user chose.
        dest: PathBuf,
    },
    /// The channel's files, newest first, at most 50 at a time. Answered by `ChannelFilesPage`.
    ListChannelFiles {
        req_id: u64,
        channel: ChannelId,
        /// Only files older than this one. `None`: from the newest.
        before: Option<FileId>,
        /// Part of a file name, at most 256 characters. Blank: any name.
        query: String,
        filter: FileFilter,
    },
    /// Give a file a link that opens without an account, or take it back: the old link then never
    /// works again. Answered by `FileOpResult`; the change comes with `MessageUpdated`.
    SetFilePublic {
        channel: ChannelId,
        file_id: FileId,
        public: bool,
    },
    /// The message it is on stays. Answered by `FileOpResult`; the change comes with
    /// `MessageUpdated`.
    DeleteFile { channel: ChannelId, file_id: FileId },

    /// Something of the server's administration. Answered by `AdminDone`; what it changes comes
    /// back to us as to everybody, with its own events.
    Admin { req_id: u64, ask: AdminAsk },
    /// A vote, an option, the closing of a poll or a look at who voted. Answered by `PollDone`.
    /// What changes one poll goes out one request at a time, in the order it was asked.
    Poll {
        req_id: u64,
        channel: ChannelId,
        message: MessageId,
        ask: PollAsk,
    },
    /// Send a poll, and `content` after it as a message of its own when it is not blank. Answered
    /// by `SendDone`, which names the poll's message, or `SendFailed`. It takes its turn among the
    /// channel's texts, and `CancelSend` stops it as it stops those.
    SendPoll {
        req_id: u64,
        channel: ChannelId,
        content: String,
        /// A message of the same channel.
        reply_to: Option<MessageId>,
        poll: PollDraft,
    },
}

/// What `ChatCommand::Admin` asks of the server. Each is answered by one `ChatEvent::AdminDone`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminAsk {
    /// Every role. Answered with `Roles`.
    Roles,
    /// Every group. Answered with `Groups`.
    Groups,
    /// Give somebody a role, or take it back.
    GiveRole {
        client: ClientId,
        role: RoleId,
        give: bool,
    },
    /// Put somebody into a group, or take them out.
    GiveGroup {
        client: ClientId,
        group: GroupId,
        give: bool,
    },
    /// Make a group. Answered with `Group`.
    CreateGroup {
        name: String,
        /// A `data:` URL with the picture.
        icon: Option<String>,
    },
    /// Disconnect somebody. They stay a member.
    Kick {
        client: ClientId,
        reason: Option<String>,
    },
    /// Everybody who is banned. Answered with `Bans`.
    Bans,
    /// Ban somebody.
    Ban {
        client: ClientId,
        /// 0: for good.
        duration_ms: u64,
        reason: Option<String>,
    },
    /// Lift a ban.
    Unban(ClientId),
    /// A code with which somebody sets a new password. Answered with `ResetCode`.
    ResetCode(ClientId),
    /// Move somebody to another voice channel.
    Move {
        client: ClientId,
        /// `None`: out of voice.
        channel: Option<ChannelId>,
    },
    /// Mute somebody for everybody, or let them speak again.
    Gag { client: ClientId, on: bool },
    /// Make a voice channel. Answered with `Channel`.
    CreateChannel {
        name: String,
        /// 0: no limit.
        user_limit: u32,
        /// The channel it goes under. `None`: at the end.
        after: Option<ChannelId>,
    },
    /// Change one thing of a channel.
    EditChannel {
        channel: ChannelId,
        edit: ChannelEdit,
    },
    /// Delete a channel, with its messages and files.
    DeleteChannel(ChannelId),
    /// Add an overwrite to a channel, or replace the one of the same role or person. One that
    /// allows and denies nothing removes it.
    SetOverwrite {
        channel: ChannelId,
        overwrite: Overwrite,
    },
    /// Remove an overwrite.
    RemoveOverwrite {
        channel: ChannelId,
        kind: OverwriteKind,
        id: Snowflake,
    },
    /// Name, version and start of the server. Answered with `ServerFacts`.
    ServerFacts,
    /// Who may register, as an administrator reads it. Answered with `Registration`.
    Settings,
    /// Open registration or make it by invite. Answered with `Registration`.
    SetRegistration(RegistrationMode),
    /// Every invite, newest first. Answered with `Invites`.
    Invites,
    /// Make an invite. Answered with `Invite`.
    CreateInvite {
        label: Option<String>,
        expires_in_ms: u64,
        /// `None`: any number of uses.
        max_uses: Option<u32>,
    },
    /// Take an invite back.
    RevokeInvite(Snowflake),
}

/// The one thing of a channel that `AdminAsk::EditChannel` changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelEdit {
    /// Its name.
    Name(String),
    /// Its description. Empty takes it away.
    Description(String),
    /// How many may be in it. 0: no limit.
    UserLimit(u32),
    /// A `data:` URL with the picture, or `None` to remove it.
    Icon(Option<String>),
    /// Its place: under this channel, or with `None` first.
    After(Option<ChannelId>),
}
