//! The chat's part of the model: the parts of [`crate::chat`] put together, and what the views
//! read of them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use pylon_call_api::{
    ClientCommand, Cue, KeyCombo, MessageDisplay, NotificationRow, Presence, Secret,
};
use pylon_chat_api::{
    ChannelId, ChatCommand, ClientId, Epoch, Message, MessageId, NO_SESSION, ProfileExtra,
    ServerLimits,
};

use crate::action::OpenMenu;
use crate::activities::HostWindow;
use crate::call;
use crate::chat::desk::{
    Alert, AutoIdle, Bell, Bookmarks, Composer, Desktop, DraftStore, GateContext, Inbox, Notice,
    NotifiedIds, PendingFile, PendingFiles, PollMemory, Popup, RecentLeavers, ShownChats,
    TrafficLog, VoiceActivity, banner_shown, cue_allowed, error_cue, silenced_by_dnd,
};
use crate::chat::layout::{
    AppShortcut, Content, Focus, GroupTab, Layout, PaneId, SavedLayouts, StageCall, StageInput,
    StageOwner, TabId, TabMenuItem, resolve_shortcut,
};
use crate::chat::messages::{
    ChatMessages, ChatNotice, ChatOutput, Divider, SearchView, typing_line,
};
use crate::chat::rows::{
    ChannelHead, ChatRows, HourFormat, Row, RowContext, RowId, RowsChange, time,
};
use crate::desktop::{DesktopRequest, FileWrite, TrayState, TrayVoice};
use crate::files::{FileEdit, FileList, FileOp, FileStore, Transfer, Viewer};
use crate::profile::{PendingWatch, ProfileDrafts, ProfileView};
use crate::servers::{Connecting, PasswordChange, ServerDialog, SignUp};
use crate::unanswered::{Sending, Unanswered};
use crate::{Changed, ClientModel, Page};

/// The program's title while not connected.
pub const APP_TITLE: &str = "Pylon";

/// The most rows the mention popup lists.
pub const MENTION_MATCHES_MAX: usize = 8;

/// A row of the mention popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MentionMatch {
    /// "Notify everyone with visibility to this channel"
    Everyone,
    Person {
        client: ClientId,
        name: String,
    },
}

/// The numbers of our own requests start here, clear of the ones the messages count.
const FIRST_REQUEST: u64 = 1 << 32;

/// A message or a new channel that is told of once the directory names its channel.
#[derive(Debug, Clone)]
pub(crate) enum Held {
    Message {
        message: Box<Message>,
        poll_comment: bool,
    },
    Created(ChannelId),
}

/// What a chat's feed looked like when its revision was last counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FeedLook {
    pub window: u64,
    pub names: u64,
    pub media: u64,
    pub divider: Option<Divider>,
    pub search: Option<SearchView>,
    pub landing: Option<u64>,
    pub editing: Option<MessageId>,
}

/// The group tab a call that is being joined is to land on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LandOn {
    pub tab: GroupTab,
    /// `None`: a DM that is only being made.
    pub channel: Option<ChannelId>,
    /// Where we were when it was asked for.
    pub from: Option<ChannelId>,
}

impl LandOn {
    pub fn is_meant_for(&self, joined: &ChannelId) -> bool {
        match &self.channel {
            Some(channel) => channel == joined,
            None => self.from.as_ref() != Some(joined),
        }
    }
}

/// What one entry point gathered for its outcome beside what the call's rules hand back.
#[derive(Debug, Clone, Default)]
pub(crate) struct Gathered {
    pub changed: Changed,
    pub commands: Vec<ClientCommand>,
    pub chat: Vec<(Epoch, ChatCommand)>,
    pub desktop: Vec<DesktopRequest>,
    pub files: Vec<FileWrite>,
}

/// Everything the window shows that is not the call's.
#[derive(Debug, Clone)]
pub struct ChatState {
    /// Messages, read state, typing, search and reactions.
    pub messages: ChatMessages,
    /// The panes and tabs.
    pub layout: Layout,
    /// Reply target and open editor of each chat.
    pub composer: Composer,
    pub drafts: DraftStore,
    /// The files waiting in each chat's composer.
    pub pending: BTreeMap<ChannelId, PendingFiles>,
    /// By the number that cancels them.
    pub sends: BTreeMap<u64, Sending>,
    pub(crate) unanswered: Vec<Unanswered>,
    /// Our own messages of which it is known which request they answer.
    pub(crate) told_apart: Vec<MessageId>,
    /// `None` while not connected.
    pub limits: Option<ServerLimits>,
    /// What people's profiles say beyond the directory.
    pub extras: BTreeMap<ClientId, ProfileExtra>,
    /// What is typed into the open editors of the profile pages.
    pub profile_drafts: ProfileDrafts,
    pub bell: Bell,
    pub inbox: Inbox,
    pub traffic: TrafficLog,
    pub bookmarks: Bookmarks,
    pub server_dialog: Option<ServerDialog>,
    /// How many invites were opened. The dialog may be open when one comes: its address and its
    /// invite then give way to the ones the dialog has here now.
    pub invites_opened: u64,
    /// The bookmark whose password the user is asked for.
    pub ask_password: Option<String>,
    pub password_change: PasswordChange,
    /// The picture or file opened over the panes.
    pub viewer: Option<Viewer>,
    /// The Files tabs' lists.
    pub file_lists: BTreeMap<ChannelId, FileList>,
    /// The dialog of a file waiting in a composer.
    pub file_edit: Option<FileEdit>,
    /// Requests on their way for a file: made public or private, or deleted.
    pub file_ops: BTreeMap<(ChannelId, pylon_chat_api::FileId), FileOp>,
    /// Bytes and text previews of files.
    pub media: FileStore,
    pub downloads: BTreeMap<u64, Transfer>,
    /// What the settings page says of its test notification, and until when.
    pub test_note: Option<(&'static str, Instant)>,

    // Bookkeeping no view reads.
    pub(crate) gathered: Gathered,
    pub(crate) desktop: Desktop,
    pub(crate) last_request: u64,
    pub(crate) server_offset_ms: i64,
    /// Kept while a session ends, when the directory is emptied before the reason is told.
    pub(crate) server_name: String,
    pub(crate) own_presence: Option<Presence>,
    pub(crate) direct: BTreeSet<ChannelId>,
    pub(crate) notified: NotifiedIds,
    pub(crate) polls: PollMemory,
    pub(crate) leavers: RecentLeavers,
    pub(crate) held: Vec<(Held, Instant)>,
    pub(crate) seed_inbox: bool,
    pub(crate) session_over: bool,

    pub(crate) shown: ShownChats,
    pub(crate) on_screen: BTreeSet<ChannelId>,
    pub(crate) voice_chat: Option<ChannelId>,
    /// The chats on screen that nothing covers.
    pub(crate) open_chats: BTreeSet<ChannelId>,
    pub(crate) reading: bool,
    pub(crate) bottoms: BTreeMap<PaneId, ChannelId>,
    pub(crate) reply_restored: BTreeSet<ChannelId>,
    pub(crate) composer_resets: BTreeMap<ChannelId, u64>,

    pub(crate) idle: AutoIdle,
    pub(crate) voice: VoiceActivity,
    pub(crate) read_idle_at: Option<Instant>,
    pub(crate) retry_at_ms: Option<u64>,

    pub(crate) layouts: SavedLayouts,
    /// The server whose tabs the layout holds.
    pub(crate) layout_host: Option<String>,
    pub(crate) layout_changed: bool,
    pub(crate) save_layout_at: Option<Instant>,
    pub(crate) restored: bool,
    pub(crate) directory_changed: bool,
    pub(crate) land_on: Option<LandOn>,
    pub(crate) watch: Option<PendingWatch>,
    /// A DM to be opened once the directory names it, and whether pinned.
    pub(crate) awaited: Option<(ChannelId, Instant)>,

    /// The rows each pane's list was last given.
    pub(crate) rows: ChatRows,
    pub(crate) rows_given: BTreeSet<(PaneId, ChannelId)>,
    /// The local day the feeds were last looked at.
    pub(crate) today: Option<jiff::civil::Date>,
    pub(crate) messages_changed: bool,
    pub(crate) names: u64,
    pub(crate) media_seen: BTreeMap<ChannelId, u64>,
    pub(crate) feed_looks: BTreeMap<ChannelId, FeedLook>,
    pub(crate) feed_revisions: BTreeMap<ChannelId, u64>,
    pub(crate) typing_seen: BTreeMap<ChannelId, Vec<ClientId>>,
    pub(crate) unread_seen: (BTreeSet<ChannelId>, BTreeMap<ChannelId, u32>),
    pub(crate) dots_seen: Vec<TabId>,
    pub(crate) profiles_seen: Vec<ProfileView>,
    pub(crate) toasts_seen: (Option<u64>, Option<u64>),
    pub(crate) title_sent: String,
    pub(crate) tray_sent: Option<TrayState>,

    pub(crate) signing_in: Option<String>,
    pub(crate) connecting: Option<Connecting>,
    pub(crate) sign_up: Option<SignUp>,
    pub(crate) new_password: Option<(u64, Secret)>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            messages: ChatMessages::new(),
            layout: Layout::new(),
            composer: Composer::default(),
            drafts: DraftStore::default(),
            pending: BTreeMap::new(),
            sends: BTreeMap::new(),
            unanswered: Vec::new(),
            told_apart: Vec::new(),
            limits: None,
            extras: BTreeMap::new(),
            profile_drafts: ProfileDrafts::default(),
            bell: Bell::default(),
            inbox: Inbox::default(),
            traffic: TrafficLog::default(),
            bookmarks: Bookmarks::default(),
            server_dialog: None,
            invites_opened: 0,
            ask_password: None,
            password_change: PasswordChange::Idle,
            viewer: None,
            file_lists: BTreeMap::new(),
            file_edit: None,
            file_ops: BTreeMap::new(),
            media: FileStore::default(),
            downloads: BTreeMap::new(),
            test_note: None,
            gathered: Gathered::default(),
            // The host takes an old notification's place by itself.
            desktop: Desktop::new(true),
            last_request: FIRST_REQUEST,
            server_offset_ms: 0,
            server_name: String::new(),
            own_presence: None,
            direct: BTreeSet::new(),
            notified: NotifiedIds::default(),
            polls: PollMemory::default(),
            leavers: RecentLeavers::default(),
            held: Vec::new(),
            seed_inbox: false,
            session_over: false,
            shown: ShownChats::default(),
            on_screen: BTreeSet::new(),
            voice_chat: None,
            open_chats: BTreeSet::new(),
            reading: false,
            bottoms: BTreeMap::new(),
            reply_restored: BTreeSet::new(),
            composer_resets: BTreeMap::new(),
            idle: AutoIdle::default(),
            voice: VoiceActivity::default(),
            read_idle_at: None,
            retry_at_ms: None,
            layouts: SavedLayouts::new(),
            layout_host: None,
            layout_changed: false,
            save_layout_at: None,
            restored: false,
            directory_changed: false,
            land_on: None,
            watch: None,
            awaited: None,
            rows: ChatRows::new(),
            rows_given: BTreeSet::new(),
            today: None,
            messages_changed: false,
            names: 0,
            media_seen: BTreeMap::new(),
            feed_looks: BTreeMap::new(),
            feed_revisions: BTreeMap::new(),
            typing_seen: BTreeMap::new(),
            unread_seen: (BTreeSet::new(), BTreeMap::new()),
            dots_seen: Vec::new(),
            profiles_seen: Vec::new(),
            toasts_seen: (None, None),
            title_sent: APP_TITLE.to_owned(),
            tray_sent: None,
            signing_in: None,
            connecting: None,
            sign_up: None,
            new_password: None,
        }
    }
}

impl ChatState {
    /// The number of a new request of ours.
    pub(crate) fn request(&mut self) -> u64 {
        self.last_request += 1;
        self.last_request
    }

    /// A command for the live session. Without one it goes nowhere, and this says so.
    pub(crate) fn send(&mut self, command: ChatCommand) -> bool {
        match self.messages.epoch() {
            Some(epoch) => {
                self.gathered.chat.push((epoch, command));
                true
            }
            None => false,
        }
    }

    /// A command that needs no session.
    pub(crate) fn send_without_session(&mut self, command: ChatCommand) {
        self.gathered.chat.push((NO_SESSION, command));
    }

    pub(crate) fn mark(&mut self, changed: Changed) {
        self.gathered.changed.insert(changed);
    }

    pub(crate) fn request_desktop(&mut self, request: DesktopRequest) {
        if request.is_shown() {
            self.mark(Changed::DESKTOP);
        }
        self.gathered.desktop.push(request);
    }

    pub(crate) fn write(&mut self, file: FileWrite) {
        self.gathered.files.push(file);
    }

    /// Notes that an operation on the layout changed it.
    pub(crate) fn tabs(&mut self, changed: bool) {
        if changed {
            self.layout_changed = true;
            self.mark(Changed::TABS);
        }
    }

    /// The files waiting in a chat's composer.
    pub fn pending_files(&self, channel: &ChannelId) -> &[PendingFile] {
        self.pending.get(channel).map_or(&[], PendingFiles::files)
    }

    /// The box's text of a chat. The view takes it when it opens the chat, and again whenever
    /// [`Self::composer_revision`] has moved.
    pub fn draft_text(&self, channel: &ChannelId) -> &str {
        self.drafts
            .get(channel.as_str())
            .map_or("", |draft| draft.text.as_str())
    }

    /// Moves when the model emptied a chat's box or put a text back into it: the view then takes the text from
    /// [`Self::draft_text`] and forgets its undo history.
    pub fn composer_revision(&self, channel: &ChannelId) -> u64 {
        self.composer_resets.get(channel).copied().unwrap_or(0)
    }

    /// Moves when anything in a chat's feed is to be drawn anew: rows, edge flags, divider, search,
    /// landing, open editor, a picture that arrived, somebody's name.
    pub fn feed_revision(&self, channel: &ChannelId) -> u64 {
        self.feed_revisions.get(channel).copied().unwrap_or(0)
    }
}

impl ClientModel {
    // ── What the views read ────────────────────────────────────────────────

    /// The one place the video stage is mounted, if any. Without one no tile is laid out.
    pub fn stage_owner(&self) -> Option<StageOwner> {
        let channel = self.active_channel()?;
        self.chat.layout.stage_owner(StageInput {
            call: Some(StageCall {
                channel,
                direct: self.is_dm_channel(channel),
            }),
            call_bar_expanded: self.core.settings.interface.call_bar_expanded,
            stage_only: self.ui.stage_only || self.ui.theatre,
            popped_out: self.ui.popped_out,
        })
    }

    /// Whether the call bar of this pane's chat holds the stage; any other call bar is slim.
    pub fn call_bar_holds_stage(&self, pane: PaneId) -> bool {
        self.stage_owner() == Some(StageOwner::CallBar(pane))
    }

    /// Whether something lies over the panes, so that nobody reads what is in them.
    pub(crate) fn panes_covered(&self) -> bool {
        self.ui.page != Page::Stage
            || self.ui.stage_only
            || self.ui.theatre
            || self.activity_covers_window()
    }

    /// Whether a channel's row is lit: a pane has its chat or its files in front, and it is not the
    /// channel we are in, whose row is marked anyway.
    pub fn is_channel_lit(&self, channel: &ChannelId) -> bool {
        self.chat
            .layout
            .visible_channels(self.active_channel())
            .contains(channel)
    }

    pub fn is_unread(&self, channel: &ChannelId) -> bool {
        self.chat.unread_seen.0.contains(channel)
    }

    /// Whether a server channel holds a mention of us that we have not read.
    pub fn has_unread_mention(&self, channel: &ChannelId) -> bool {
        self.mention_count(channel) > 0
    }

    /// How many messages of a server channel mention us and are not read yet, as far as they arrived
    /// in this session: the server does not say it of older ones.
    pub fn mention_count(&self, channel: &ChannelId) -> u32 {
        self.chat.unread_seen.1.get(channel).copied().unwrap_or(0)
    }

    /// The conversations waiting for us, whether or not the badge is switched on.
    pub fn waiting_conversations(&self) -> usize {
        self.chat
            .messages
            .waiting_count(|channel| self.chat.direct.contains(channel))
    }

    /// Whether a tab gets the unread dot: a chat behind another tab with something unread.
    pub fn is_tab_unread(&self, tab: TabId) -> bool {
        self.chat.dots_seen.contains(&tab)
    }

    /// What a tab is called.
    pub fn tab_title(&self, content: &Content) -> String {
        match content {
            Content::Chat(channel) | Content::Files(channel) | Content::ChannelDetails(channel) => {
                call::channel_display_name(channel, self.self_id(), &self.core.directory)
            }
            Content::Streams(_) => "Streams".to_owned(),
            Content::Profile(client) => self
                .core
                .directory
                .clients
                .get(client)
                .map(|c| c.name.clone())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "User".to_owned()),
            Content::ServerTraffic => self.server_title(),
            Content::ServerSummary => "Server Summary".to_owned(),
            Content::Bans => "Bans".to_owned(),
            Content::ServerSettings => "Server Settings".to_owned(),
            Content::ConnectionInfo => "Connection Info".to_owned(),
            Content::Activity(room) => self.activity_name(room),
        }
    }

    /// The items of a tab's menu, on a canvas of this size.
    pub fn tab_menu(&self, tab: TabId, width: f32, height: f32) -> Vec<TabMenuItem> {
        self.chat
            .layout
            .tab_menu(tab, width, height, |content| self.subject_exists(content))
    }

    /// The server's name, else the bookmark's, else its address.
    pub fn server_title(&self) -> String {
        let bookmark = self.chat.bookmarks.connected();
        [
            self.core.directory.server_name.as_str(),
            bookmark.map_or("", |b| b.nickname.as_str()),
            self.server_host().unwrap_or(""),
        ]
        .into_iter()
        .find(|name| !name.is_empty())
        .unwrap_or(APP_TITLE)
        .to_owned()
    }

    /// "Pylon HQ | Joined as chris", or the program's name while not connected.
    pub fn window_title(&self) -> String {
        if self.server_host().is_none() {
            return APP_TITLE.to_owned();
        }
        let user = self.login_name();
        if user.is_empty() {
            self.server_title()
        } else {
            format!("{} | Joined as {user}", self.server_title())
        }
    }

    /// The login name we are connected with, as far as it is known.
    pub fn login_name(&self) -> &str {
        self.chat
            .bookmarks
            .connected()
            .map(|b| b.username.as_str())
            .or(self.chat.signing_in.as_deref())
            .unwrap_or(&self.core.settings.interface.user)
    }

    /// Brings a pane's list of a chat up to date and says what changed since the last call for the
    /// two. Told once: whoever calls this applies it to its list. To be called when
    /// [`ChatState::feed_revision`] has moved; when nothing changed it costs nothing.
    pub fn update_rows(&mut self, pane: PaneId, channel: &ChannelId, now: Instant) -> RowsChange {
        let me = self.self_id();
        let directory = &self.core.directory;
        let info = directory.channels.iter().find(|c| &c.id == channel);
        let name = call::channel_display_name(channel, me, directory);
        let direct = self.chat.direct.contains(channel);
        let partner =
            info.filter(|_| direct)
                .and_then(|info| match call::dm_others(info, me).as_slice() {
                    [one] => directory.clients.get(*one)?.avatar.as_deref(),
                    _ => None,
                });
        let context = RowContext {
            channel: ChannelHead {
                name: &name,
                icon: info.and_then(|info| info.icon.as_deref()).or(partner),
                direct,
            },
            now_ms: self.unix_now(now),
            zone: &self.host.zone,
            hours: self.hours(),
            compact: self.core.settings.chat.message_display == MessageDisplay::Compact,
        };
        self.chat.rows_given.insert((pane, channel.clone()));
        self.chat
            .rows
            .update(&self.chat.messages, pane.0, channel, &context)
    }

    /// The rows of a pane's list as of the last [`Self::update_rows`].
    pub fn rows(&self, pane: PaneId, channel: &ChannelId) -> &[Row] {
        self.chat.rows.rows(pane.0, channel)
    }

    /// Where a row is in a pane's list, to scroll to it.
    pub fn row_index(&self, pane: PaneId, channel: &ChannelId, row: &RowId) -> Option<usize> {
        self.chat.rows.index_of(pane.0, channel, row)
    }

    /// "Mia is typing…" above a chat's composer.
    pub fn typing_text(&self, channel: &ChannelId) -> Option<String> {
        let names: Vec<&str> = self
            .chat
            .messages
            .typing_in(channel)
            .iter()
            .map(|client| self.name_of(client))
            .collect();
        typing_line(&names)
    }

    /// The rows of the mention popup for what was typed after the `@`: everyone first, then the
    /// people whose name contains it, in the order their accounts were made.
    pub fn mention_matches(&self, query: &str) -> Vec<MentionMatch> {
        let query = query.to_lowercase();
        let mut people: Vec<_> = self
            .core
            .directory
            .clients
            .iter()
            .filter(|(_, info)| !info.name.is_empty() && info.name.to_lowercase().contains(&query))
            .collect();
        people.sort_by_key(|(client, _)| client.as_u64());
        let people = people
            .into_iter()
            .map(|(client, info)| MentionMatch::Person {
                client: client.clone(),
                name: info.name.clone(),
            });
        "everyone"
            .contains(&query)
            .then_some(MentionMatch::Everyone)
            .into_iter()
            .chain(people)
            .take(MENTION_MATCHES_MAX)
            .collect()
    }

    /// Somebody's name, "Unknown" for one who is gone.
    pub fn name_of(&self, client: &ClientId) -> &str {
        self.core
            .directory
            .clients
            .get(client)
            .map(|c| c.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("Unknown")
    }

    /// Whether a chat's composer takes text: we are connected and the channel exists.
    pub fn can_write_in(&self, channel: &ChannelId) -> bool {
        self.chat.messages.epoch().is_some() && self.channel_exists(channel)
    }

    /// The toast beside the bell.
    pub fn bell_toast(&self, now: Instant) -> Option<&Notice> {
        self.chat.bell.toast(self.unix_now(now))
    }

    /// The toast beside the inbox.
    pub fn inbox_toast(&self, now: Instant) -> Option<&Alert> {
        self.chat.inbox.toast(self.unix_now(now))
    }

    /// The tab shortcut a key press in our window triggers. The press is consumed when there is
    /// one. None while the settings are open, a dialog or a menu lies over the tabs, a key is being
    /// recorded, or we are not connected.
    pub fn app_shortcut(&self, combo: Option<&KeyCombo>, focus: Focus) -> Option<AppShortcut> {
        let listening = self.ui.page == Page::Stage
            && self.server_host().is_some()
            && !self.covers_panes()
            && self.ui.capturing_key.is_none()
            && self.ui.capturing_shortcut.is_none();
        listening
            .then(|| resolve_shortcut(&self.core.settings.shortcuts, combo, focus))
            .flatten()
    }

    /// Whether times of day are written with 12 hours: the setting, else the system's way.
    pub fn uses_12_hours(&self) -> bool {
        match self.core.settings.chat.clock {
            pylon_call_api::ClockFormat::Auto => self.host.twelve_hour,
            pylon_call_api::ClockFormat::H12 => true,
            pylon_call_api::ClockFormat::H24 => false,
        }
    }

    fn hours(&self) -> HourFormat {
        if self.uses_12_hours() {
            HourFormat::H12
        } else {
            HourFormat::H24
        }
    }

    /// The time of day at a moment, as the feed writes it: "9:41 AM" or "09:41".
    pub fn clock_text(&self, at_ms: u64) -> String {
        time::local(at_ms, &self.host.zone)
            .map(|at| time::hour_minute(at, self.hours()))
            .unwrap_or_default()
    }

    /// The day and the time of a moment: "Dec 23, 2:14 PM" or "Dec 23, 14:14".
    pub fn short_date_time(&self, at_ms: u64) -> String {
        time::local(at_ms, &self.host.zone)
            .map(|at| time::short_date_time(at, self.hours()))
            .unwrap_or_default()
    }

    /// Whether we may delete a file of a channel and make it public or private: it is ours, or we
    /// moderate the channel.
    pub fn can_change_file(&self, channel: &ChannelId, uploader: &ClientId) -> bool {
        self.self_id() == Some(uploader) || self.moderates(channel)
    }

    /// Whether the system is to be kept from sleeping. The display is its own matter
    /// ([`Self::keeps_display_awake`]).
    pub fn keeps_system_awake(&self) -> bool {
        self.core.settings.general.keep_system_awake && !self.ui.quitting
    }

    /// What the tray's icon shows.
    pub fn tray_state(&self) -> TrayState {
        let call = &self.core.call;
        let voice = if call.deafened {
            TrayVoice::Deafened
        } else if call.muted {
            TrayVoice::Muted
        } else if self.core.local_sound {
            TrayVoice::Talking
        } else {
            TrayVoice::Idle
        };
        TrayState {
            voice,
            unread: self.chat.desktop.attention.count(),
        }
    }

    // ── What the rules share ───────────────────────────────────────────────

    /// The time by this machine's clock.
    pub(crate) fn unix_now(&self, now: Instant) -> u64 {
        self.estimated_unix_ms(now).unwrap_or(0)
    }

    /// The time by the server's clock.
    pub(crate) fn server_now(&self, now: Instant) -> u64 {
        self.unix_now(now)
            .saturating_add_signed(self.chat.server_offset_ms)
    }

    /// Whether there is such a channel, as far as we may see it.
    pub(crate) fn channel_exists(&self, channel: &ChannelId) -> bool {
        self.core
            .directory
            .channels
            .iter()
            .any(|c| &c.id == channel)
            && self.sees(channel)
    }

    pub(crate) fn subject_exists(&self, content: &Content) -> bool {
        content.subject_exists(
            |channel| self.channel_exists(channel),
            |client| self.core.directory.clients.contains_key(client),
        )
    }

    /// The directory of the session we are in is here: it names ourselves.
    pub(crate) fn roster_is_here(&self) -> bool {
        self.self_id()
            .is_some_and(|me| self.core.directory.clients.contains_key(me))
    }

    /// Our own status is Do Not Disturb.
    pub(crate) fn do_not_disturb(&self) -> bool {
        self.chat.own_presence == Some(Presence::DoNotDisturb)
    }

    /// Whether a sound may play: its row's state, deafened or not, and Do Not Disturb for those by
    /// which somebody wants us.
    pub(crate) fn cue_may_play(&self, cue: Cue) -> bool {
        cue_allowed(
            cue,
            &self.core.settings.notifications,
            self.effective_deafened(),
        ) && !(silenced_by_dnd(cue) && self.do_not_disturb())
    }

    pub(crate) fn play(&mut self, cue: Cue) {
        if self.cue_may_play(cue) {
            self.chat
                .gathered
                .commands
                .push(ClientCommand::PlayCue(cue));
        }
    }

    /// Whether the banner of a sound's event shows.
    pub(crate) fn banner(&self, cue: Cue) -> bool {
        banner_shown(cue, &self.core.settings.notifications)
    }

    /// A toast that says something without a sound. One that is up already starts over.
    pub(crate) fn say(&mut self, text: impl Into<String>, now: Instant) {
        let text = text.into();
        self.ui.notices.retain(|notice| notice.text != text);
        self.push_notice(text, now);
        self.chat.mark(Changed::OVERLAY);
    }

    /// Something failed: its sound, and its toast where the row's banner is on. `status` is the
    /// server's, when it answered.
    pub(crate) fn say_error(&mut self, text: impl Into<String>, status: Option<u16>, now: Instant) {
        let text = text.into();
        let cue = error_cue(status, &text);
        self.play(cue);
        if self.banner(cue) {
            self.say(text, now);
        }
    }

    /// Raises an event's desktop notification and flash, as far as the settings let it.
    pub(crate) fn raise(&mut self, popup: Popup) {
        let server = self.server_host().unwrap_or_default().to_owned();
        self.raise_from(popup, &server);
    }

    pub(crate) fn raise_from(&mut self, popup: Popup, server: &str) {
        let settings = self.core.settings.clone();
        let at = GateContext {
            supported: self.host.notifications,
            focused: self.host.window.focused,
            dnd: self.do_not_disturb(),
            deafened: self.effective_deafened(),
            server,
            settings: &settings.notifications,
        };
        let (_, effects) = self.chat.desktop.raise(popup, &at);
        for effect in effects {
            self.chat.request_desktop(effect.into());
        }
    }

    pub(crate) fn close_popup(&mut self, key: &str) {
        for effect in self.chat.desktop.close(key) {
            self.chat.request_desktop(effect.into());
        }
    }

    /// Runs something on the messages and takes what it asks for.
    pub(crate) fn with_messages(
        &mut self,
        now: Instant,
        change: impl FnOnce(&mut ChatMessages) -> ChatOutput,
    ) {
        let waiting = self.chat.inbox.waiting(self.chat.messages.cursors());
        let out = change(&mut self.chat.messages);
        if self
            .chat
            .inbox
            .read_since(&waiting, self.chat.messages.cursors())
        {
            self.chat.mark(Changed::INBOX);
        }
        self.chat.messages_changed = true;
        for command in out.commands {
            self.chat.send(command);
        }
        for notice in out.notices {
            let text = notice.text();
            match &notice {
                ChatNotice::JumpTargetGone | ChatNotice::JumpChannelClosed => self.say(text, now),
                ChatNotice::LatestLoadFailed { error, .. }
                | ChatNotice::JumpFailed(error)
                | ChatNotice::ReactionFailed { error, .. } => {
                    self.say_error(text, crate::chat_events::status_of(error), now);
                }
            }
        }
    }

    /// Shows the panes: what lies over them goes.
    pub(crate) fn uncover_panes(&mut self) {
        let (mut changed, mut commands) = (Changed::EMPTY, Vec::new());
        self.leave_settings_if_open(&mut changed, &mut commands);
        self.leave_stage_only(&mut changed);
        self.leave_theatre(&mut changed);
        self.leave_activity_fullscreen(HostWindow::Main);
        self.chat.mark(changed);
        self.chat.gathered.commands.append(&mut commands);
    }

    /// Opens something as the active pane's tab, or goes to the tab that has it there.
    pub(crate) fn open_tab(&mut self, content: Content, pinned: bool) {
        let opened = self.chat.layout.open(content, None, pinned);
        self.chat.tabs(opened);
    }

    /// Opens a chat from outside the panes. Its alert goes, though the chat was in front already.
    pub(crate) fn show_chat(&mut self, channel: ChannelId, pinned: bool) {
        self.uncover_panes();
        let alerts = self.chat.inbox.alerts().len();
        self.chat.inbox.read(|read| read == &channel);
        if alerts != self.chat.inbox.alerts().len() {
            self.chat.mark(Changed::INBOX);
        }
        self.open_tab(Content::Chat(channel), pinned);
    }

    /// The tab that shows a chat: the active pane's front one, else another pane's, else none.
    pub(crate) fn front_chat_tab(&self, channel: &ChannelId) -> Option<TabId> {
        let layout = &self.chat.layout;
        let active = layout.active_pane();
        active
            .into_iter()
            .chain(layout.panes())
            .filter_map(|pane| layout.front_tab(pane))
            .find(|tab| matches!(&tab.content, Content::Chat(shown) if shown == channel))
            .map(|tab| tab.id)
    }

    /// The chat the active pane has in front.
    pub(crate) fn active_chat(&self) -> Option<&ChannelId> {
        match &self.chat.layout.active_tab()?.content {
            Content::Chat(channel) => Some(channel),
            _ => None,
        }
    }

    /// Whether the direct call's bar is on screen.
    pub(crate) fn shows_call_bar_of(&self, channel: &ChannelId) -> bool {
        self.chat.open_chats.contains(channel) && self.chat.direct.contains(channel)
    }

    /// Opens or closes a menu, the bell's and the inbox's panels among them.
    pub(crate) fn sync_panels(&mut self) {
        let bell = self.ui.open_menu == Some(OpenMenu::Bell);
        let inbox = self.ui.open_menu == Some(OpenMenu::Inbox);
        if self.chat.bell.is_open() != bell {
            self.chat.bell.set_open(bell);
            self.chat.mark(Changed::INBOX);
        }
        if self.chat.inbox.is_open() != inbox {
            self.chat.inbox.set_open(inbox);
            self.chat.mark(Changed::INBOX);
        }
    }

    /// The row a stream's or a join's notification goes by exists only for its cue.
    pub(crate) fn has_desktop_row(&self, cue: Cue) -> bool {
        self.core
            .settings
            .notifications
            .os_row(NotificationRow::Sound(cue))
            .unwrap_or(false)
    }
}
