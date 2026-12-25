use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use crate::{
    ActivityProtocolSupport, ActivityRoom, ActivityRoomClosed, ActivityRoomUpdate, AnswerId, Ban,
    ChannelAdmin, ChannelFileEntry, ChannelId, ClientId, FileId, Group, Invite, Message, MessageId,
    Poll, PollAnswer, ProfileExtra, RegistrationMode, RequestError, Role, Secret, ServerFacts,
    ServerLimits, ServerProbe, Tags,
};

/// What the core says. A page of messages or files is in the server's order, newest first.
///
/// `at_unix_ms` is when the event reached this machine, by this machine's clock. Times that come
/// from the server are by the server's clock, and the two may differ.
///
/// In every answer, `req_id` and what else names the request are as they were given with it, and
/// `error`, or the `Err` of `result`, is why it came to nothing.
#[derive(Debug, Clone)]
pub enum ChatEvent {
    /// We are signed in. The first event of its epoch, which is the live one from here on: events of
    /// every other epoch but `NO_SESSION` are to be dropped.
    SessionOpened {
        /// Our own account.
        me: ClientId,
    },
    /// We are signed out, for whatever reason. The last event of its epoch: requests still on their
    /// way get no answer. A lost connection that is being made again does not close the session.
    SessionClosed,
    /// The limits of the server we are signed in to, at most once per session.
    ServerLimits(ServerLimits),
    /// Which versions of the activity rooms the server we are signed in to speaks. Comes with
    /// `ServerLimits`; until it does, nothing is known of them.
    ActivitySupport(ActivityProtocolSupport),
    /// What a server says about itself.
    ServerProbed {
        req_id: u64,
        result: Result<ServerProbe, RequestError>,
    },
    /// The server took us in, as a new account or with the new password. We are not connected yet:
    /// the token starts a session once.
    AccountAuthReady {
        req_id: u64,
        host: String,
        username: String,
        refresh_token: Secret,
        kind: AuthReadyKind,
    },
    /// No account was made, or no new password set.
    AccountAuthFailed {
        req_id: u64,
        /// Among its codes: `invite_required`, `invite_invalid`, `username_taken`,
        /// `invalid_reset_code`, `user_banned`.
        error: RequestError,
    },
    /// Whether our password was changed.
    PasswordChanged {
        req_id: u64,
        /// `invalid_password`: the current one was wrong.
        result: Result<(), RequestError>,
    },

    /// The server's snapshot at the start of a connection. Each map replaces what was held. The
    /// call core's directory may be ahead of it or behind it.
    ReadyChat {
        /// `false` for a session's first. `true` when the event socket was lost and could not go on
        /// where it stopped: messages, edits and deletes may have been missed meanwhile.
        was_resync: bool,
        /// How far we have read each channel. `None`, or a channel left out: never read.
        read_states: BTreeMap<ChannelId, Option<MessageId>>,
        /// Each channel's newest message. `None`: it has none.
        channel_last_message: BTreeMap<ChannelId, Option<MessageId>>,
        extras: BTreeMap<ClientId, ProfileExtra>,
        /// The open activity rooms of the channels we can see. Replaces what was held.
        rooms: Vec<ActivityRoom>,
        /// The server's time minus this machine's: positive when the server's clock is ahead. Added
        /// to this machine's time it gives the server's. `None`: not known.
        server_clock_offset_ms: Option<i64>,
    },
    /// Everybody's again, after the event socket was lost and went on where it stopped. Replaces
    /// what was held.
    ExtrasSynced(BTreeMap<ClientId, ProfileExtra>),
    /// Somebody's About me, status message, last seen or build changed, or somebody is new. Also our
    /// own.
    ExtraChanged {
        client: ClientId,
        extra: ProfileExtra,
    },
    /// Somebody made an account on the server.
    NewUserJoined {
        client: ClientId,
        name: String,
        at_unix_ms: u64,
    },
    /// Disconnected by a moderator. They stay a member and may come back.
    MemberKicked {
        client: ClientId,
        name: String,
        reason: Option<String>,
        at_unix_ms: u64,
    },
    /// No longer a member.
    MemberBanned {
        client: ClientId,
        name: String,
        reason: Option<String>,
        at_unix_ms: u64,
    },
    /// A channel was made, a new DM too, or something about it was changed: its name, description,
    /// icon, place or permissions. The directory says what it is now.
    ChannelUpdated {
        channel: ChannelId,
        /// A new channel, not a change to one.
        created: bool,
        /// Its newest message when the server wrote this.
        last_message_id: Option<MessageId>,
    },

    /// The channel's newest messages. The `bool`: its first message is among them, there is nothing
    /// older.
    LatestPage {
        req_id: u64,
        channel: ChannelId,
        result: Result<(Vec<Message>, bool), RequestError>,
    },
    /// The messages just before one. The `bool`: there is nothing older than these.
    OlderPage {
        req_id: u64,
        channel: ChannelId,
        before: MessageId,
        result: Result<(Vec<Message>, bool), RequestError>,
    },
    /// The messages just after one. The `bool`: there was nothing newer than these when the server
    /// answered.
    NewerPage {
        req_id: u64,
        channel: ChannelId,
        after: MessageId,
        result: Result<(Vec<Message>, bool), RequestError>,
    },
    /// The messages on both sides of one. The first `bool`: there is nothing older than these. The
    /// second: nothing newer. Both are known only from a page that is not full, and are `true`
    /// together.
    AroundPage {
        req_id: u64,
        channel: ChannelId,
        around: MessageId,
        /// 404: the channel is not one we can open.
        result: Result<(Vec<Message>, bool, bool), RequestError>,
    },

    /// Anybody's new message, ours included.
    MessageCreated(Message),
    /// The whole message as it is now: edited, its link previews found, or a file of it made public,
    /// made private or deleted. Its reactions are current too.
    MessageUpdated {
        channel: ChannelId,
        message: Message,
    },
    /// A message is gone, whoever deleted it.
    MessageDeleted {
        channel: ChannelId,
        message_id: MessageId,
        /// The channel's newest message now, which may be older than the one before. `None`: it has
        /// none left.
        last_message_id: Option<MessageId>,
    },
    /// Somebody added or took back one reaction. Our own come too, from this device or another.
    ReactionChanged {
        channel: ChannelId,
        message_id: MessageId,
        emoji: String,
        client: ClientId,
        added: bool,
    },
    /// Who reacted to a message with an emoji.
    ReactorsLoaded {
        channel: ChannelId,
        message_id: MessageId,
        emoji: String,
        /// As it was given with the request.
        expected_count: u32,
        /// At most 9, in the order of their ids.
        result: Result<Vec<ClientId>, RequestError>,
    },
    /// We read a channel, on this device or another.
    ReadStateUpdated {
        channel: ChannelId,
        last_acknowledged_message_id: Option<MessageId>,
    },
    /// Somebody is typing. Comes again while they go on.
    TypingStarted {
        channel: ChannelId,
        client: ClientId,
        at_unix_ms: u64,
    },

    /// The DM's channel. The directory may not know it yet when it is new.
    DmOpened {
        recipient: ClientId,
        result: Result<ChannelId, RequestError>,
    },
    /// The DM the poke went to. 429: too many pokes.
    PokeResult {
        client: ClientId,
        result: Result<ChannelId, RequestError>,
    },
    /// How much of a send with files is out, at most 10 times a second. `total` counts what goes
    /// over the wire, a little more than the files.
    UploadProgress { req_id: u64, sent: u64, total: u64 },
    /// The server has the message.
    SendDone {
        req_id: u64,
        channel: ChannelId,
        message_id: MessageId,
    },
    /// The message was not sent. After a refusal the server does not have it and will not get it.
    /// After `RequestError::NoAnswer` that is not known: the server may have taken it, and it then
    /// arrives as `MessageCreated` like any other.
    SendFailed {
        req_id: u64,
        channel: ChannelId,
        error: RequestError,
    },
    /// The message is as it was.
    EditFailed {
        req_id: u64,
        channel: ChannelId,
        error: RequestError,
    },
    /// The message is still there.
    DeleteFailed {
        req_id: u64,
        channel: ChannelId,
        error: RequestError,
    },
    /// Our reaction is as it was before.
    ReactionFailed {
        channel: ChannelId,
        message_id: MessageId,
        emoji: String,
        /// What was asked for: to add it, or to take it back.
        added: bool,
        error: RequestError,
    },
    /// A change of our own profile was refused. Of several fields asked for at once none was taken,
    /// and this comes for each.
    SelfPatchFailed {
        /// `nickname`, `about` or `avatar`.
        field: &'static str,
        error: RequestError,
    },
    /// Our status or status message was not changed.
    PresenceFailed { message: String },
    /// The event socket refused a request of ours that has no event of its own for that (op 0).
    ServerError { code: String, message: String },

    /// A whole file.
    AttachmentBytes {
        /// As it was given with the request.
        url: String,
        result: Result<Arc<[u8]>, RequestError>,
    },
    /// The start of a file as text.
    TextPreviewLoaded {
        file_id: FileId,
        /// As it was given with the request: a short preview and a long one of the same file are
        /// two answers.
        max_bytes: usize,
        /// The text, and whether the file goes on after it. A character cut in two at the end is
        /// left out.
        result: Result<(String, bool), RequestError>,
    },
    /// How much of a file is here.
    DownloadProgress {
        req_id: u64,
        received: u64,
        /// `None`: the server did not say.
        total: Option<u64>,
    },
    /// The file is saved, or was not.
    DownloadFinished {
        req_id: u64,
        /// The file's own name, as it was given with the request.
        filename: String,
        /// Where it was saved.
        result: Result<PathBuf, RequestError>,
    },
    /// Some of a channel's files.
    ChannelFilesPage {
        req_id: u64,
        channel: ChannelId,
        before: Option<FileId>,
        /// The files, and whether there may be older ones.
        result: Result<(Vec<ChannelFileEntry>, bool), RequestError>,
    },
    /// Whether a file was made public or private, or deleted, as was asked for.
    FileOpResult {
        channel: ChannelId,
        file_id: FileId,
        result: Result<(), RequestError>,
    },

    /// The answer to `ChatCommand::Admin`.
    AdminDone {
        req_id: u64,
        result: Result<AdminAnswer, RequestError>,
    },
    /// Everybody's roles and groups and what every channel's administrators set on it, as the
    /// server's snapshot at the start of a connection has them. Replaces what was held. It follows
    /// that connection's `ReadyChat`, and is left out when it holds nothing and nothing was held:
    /// an entry that is missing, or holds nothing, means none.
    RosterReady {
        tags: BTreeMap<ClientId, Tags>,
        channels: BTreeMap<ChannelId, ChannelAdmin>,
    },
    /// Somebody's roles or groups changed. Always all of them.
    TagsChanged { client: ClientId, tags: Tags },
    /// What is set on a channel changed. Always all of it.
    ChannelAdminChanged {
        channel: ChannelId,
        admin: ChannelAdmin,
    },
    /// A group was made, or with `gone` deleted.
    GroupChanged { group: Group, gone: bool },
    /// Somebody's ban was lifted. A ban that runs out tells nobody.
    BanLifted(ClientId),

    /// The answer to `ChatCommand::Poll`.
    PollDone {
        req_id: u64,
        channel: ChannelId,
        message: MessageId,
        result: Result<PollAnswer, RequestError>,
    },
    /// A poll changed, ours or anybody's. It does not say what we voted for.
    PollChanged {
        channel: ChannelId,
        message: MessageId,
        poll: Poll,
    },
    /// What we voted for in a poll, after a vote of ours, from this device or another. Not told
    /// when an option we voted for is removed: our votes for options that are gone go with them.
    PollMine {
        channel: ChannelId,
        message: MessageId,
        /// The poll's generation this belongs to.
        generation: u64,
        answers: Vec<AnswerId>,
    },

    /// An activity room opened. One that is known already is replaced by this.
    ActivityRoomOpened(ActivityRoom),
    /// Who is in a room, or what it is doing, changed. Both are as they are now. May name a room
    /// that is not known.
    ActivityRoomUpdated(ActivityRoomUpdate),
    /// A room is over. May name one that is not known. The rooms of a deleted channel go with it,
    /// without this.
    ActivityRoomClosed(ActivityRoomClosed),
}

/// What `ChatCommand::Admin` came to. A request that only changes something answers `Done`, unless
/// another variant is named at its `AdminAsk`.
#[derive(Debug, Clone)]
pub enum AdminAnswer {
    Done,
    Roles(Vec<Role>),
    Groups(Vec<Group>),
    /// The group that was made.
    Group(Group),
    Bans(Vec<Ban>),
    ResetCode {
        /// It sets a password by itself, so it is as secret as one.
        code: Secret,
        /// In Unix milliseconds of the server's clock.
        expires_at_ms: u64,
    },
    /// The channel that was made.
    Channel(ChannelId),
    ServerFacts(ServerFacts),
    Registration(RegistrationMode),
    Invites(Vec<Invite>),
    /// The invite that was made.
    Invite(Invite),
}

/// Which way an account was signed in without its old password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthReadyKind {
    /// A new account.
    Registered,
    /// A new password, set with a reset code.
    Recovered,
}
