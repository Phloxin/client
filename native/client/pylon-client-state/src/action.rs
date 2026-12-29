use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use pylon_call_api::{
    AppShortcutSettings, AppearanceSettings, AudioLevel, AudioSettings, ChannelId, ChatSettings,
    ClientId, Cue, GeneralSettings, InterfaceSettings, KeyAction, KeyCombo, KeySettings,
    MotionSettings, NotificationSettings, PlayerSettings, Secret, ShareOptions, ShareRequest,
    SoundSettings, TileKey, VideoSettings, VideoSource, WindowBounds,
};
use pylon_chat_api::MessageId;

use crate::activities::ActivityAction;
use crate::admin::AdminAction;
use crate::call::ConfirmDialog;
use crate::chat::layout::{AppShortcut, TabId};
use crate::chat_actions::{ChatAction, DeskAction, TabAction};
use crate::debug::DebugAction;
use crate::files::FileAction;
use crate::polls::PollAction;
use crate::profile::MeAction;
use crate::servers::ServerAction;
use crate::stream_view::Zoom;
use crate::updater::UpdaterAction;

/// Source of a key press or release event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeySource {
    Global,
    FocusedWindow,
}

/// Top-level page currently displayed in the main content area.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Page {
    SignIn,
    Stage,
    Settings,
}

/// Active tab of the sidebar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SidebarTab {
    #[default]
    Channels,
    People,
}

/// Active tab of the settings page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    #[default]
    Audio,
    Video,
    Keys,
    General,
    /// Offered only while connected.
    Account,
    Appearance,
    Notifications,
}

/// Active tab of the Windows screen source picker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SharePickerTab {
    #[default]
    Screens,
    Apps,
}

/// State of the screen share source picker dialog while open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePickerState {
    pub replacing: bool,
    pub tab: SharePickerTab,
    pub listed_sources: bool,
    pub listed_sound_apps: bool,
}

/// Currently open context menu, popover, or dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenMenu {
    ServerMenu,
    MemberMenu {
        client: ClientId,
        channel: Option<ChannelId>,
    },
    TileMenu(TileKey),
    ConnectionPopover,
    ViewerList(TileKey),
    StreamSettings,
    Select(String),
    /// The bell's notices.
    Bell,
    /// The unread DMs.
    Inbox,
    Tab(TabId),
    /// A channel's row.
    Channel(ChannelId),
    Message {
        channel: ChannelId,
        message: MessageId,
    },
    /// A file on a message.
    File {
        channel: ChannelId,
        message: MessageId,
        file: pylon_chat_api::FileId,
    },
    /// The composer's "+".
    Attach(ChannelId),
    /// The emoji picker of a composer, or for a reaction to a message.
    Emoji {
        channel: ChannelId,
        message: Option<MessageId>,
    },
    /// Our own status, on our profile.
    Status,
    /// Our own picture, on our profile.
    Avatar,
    /// The filter of the people in the sidebar.
    PeopleFilter,
    /// The emoji picker of an option of the poll being made.
    PlusPollEmoji,
}

impl OpenMenu {
    /// Whether it is about something that ends with the chat's session.
    pub(crate) fn is_of_the_chat(&self) -> bool {
        matches!(
            self,
            Self::Bell
                | Self::Inbox
                | Self::Tab(_)
                | Self::Channel(_)
                | Self::Message { .. }
                | Self::File { .. }
                | Self::Attach(_)
                | Self::Emoji { .. }
                | Self::Status
                | Self::Avatar
                | Self::PeopleFilter
                | Self::PlusPollEmoji
        )
    }
}

/// One transient notice displayed at the bottom right of the stage (6 s lifetime).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedNotice {
    pub id: u64,
    pub text: String,
    pub expires_at: Instant,
}

/// An error message displayed under a voice channel row or a DM call bar (10 s lifetime).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelError {
    pub text: String,
    pub expires_at: Instant,
    /// When `false`, media becoming ready does not clear this error early (e.g. mic fallback or
    /// share sound lost).
    pub clear_on_connected: bool,
    /// Distinguishes microphone trouble errors so they clear when `input_trouble` becomes `None`.
    pub from_mic_trouble: bool,
}

/// Record of an unanswered incoming call for a DM channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissedCall {
    pub channel: ChannelId,
    pub caller: ClientId,
}

/// UI-only state owned by the model (never persisted directly here).
#[derive(Debug, Clone)]
pub struct UiState {
    pub page: Page,
    pub sidebar_tab: SidebarTab,
    pub settings_tab: SettingsTab,
    pub people_search: String,
    pub selected_tile: Option<TileKey>,
    pub strip_collapsed: bool,
    pub collapsed_channels: BTreeSet<ChannelId>,
    pub open_menu: Option<OpenMenu>,
    pub active_tooltip: Option<String>,
    pub confirm: Option<ConfirmDialog>,
    pub share_picker: Option<SharePickerState>,
    pub hide_incoming_overlay: bool,
    pub notices: Vec<TimedNotice>,
    pub channel_errors: BTreeMap<ChannelId, ChannelError>,
    pub missed_calls: BTreeMap<ChannelId, MissedCall>,
    pub stage_chrome_visible: bool,
    pub stage_chrome_hide_at: Option<Instant>,
    pub stage_control_focused: bool,
    pub capturing_key: Option<KeyAction>,
    pub level_meter_active: bool,
    pub mic_test_active: bool,
    pub ptt_active: bool,
    pub want_fullscreen: bool,
    /// The stage is alone in the window, by its own fullscreen button.
    pub stage_only: bool,
    /// Whether the window was fullscreen before that.
    pub was_fullscreen: bool,
    /// The stage fills the window, which stays the size it is, with the people of the call on it.
    pub theatre: bool,
    /// The stage is open in a separate pop-out window instead of inside the main window.
    pub popped_out: bool,
    /// The focused stream while it is zoomed in, and how far. What it is for the tile that is
    /// focused now says `ClientModel::stage_zoom`.
    pub zoomed: Option<(TileKey, Zoom)>,
    /// The tab being dragged.
    pub tab_drag: Option<TabId>,
    /// The tab shortcut whose new keys are being recorded.
    pub capturing_shortcut: Option<AppShortcut>,
    pub rejoined_banner_until: Option<Instant>,
    pub call_joined_at: Option<Instant>,
    pub loading_since: BTreeMap<TileKey, Instant>,
    pub self_preview_enabled: BTreeMap<VideoSource, bool>,
    pub quitting: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            page: Page::SignIn,
            sidebar_tab: SidebarTab::Channels,
            settings_tab: SettingsTab::Audio,
            people_search: String::new(),
            selected_tile: None,
            strip_collapsed: false,
            collapsed_channels: BTreeSet::new(),
            open_menu: None,
            active_tooltip: None,
            confirm: None,
            share_picker: None,
            hide_incoming_overlay: false,
            notices: Vec::new(),
            channel_errors: BTreeMap::new(),
            missed_calls: BTreeMap::new(),
            stage_chrome_visible: false,
            stage_chrome_hide_at: None,
            stage_control_focused: false,
            capturing_key: None,
            level_meter_active: false,
            mic_test_active: false,
            ptt_active: false,
            want_fullscreen: false,
            stage_only: false,
            was_fullscreen: false,
            theatre: false,
            popped_out: false,
            zoomed: None,
            tab_drag: None,
            capturing_shortcut: None,
            rejoined_banner_until: None,
            call_joined_at: None,
            loading_since: BTreeMap::new(),
            self_preview_enabled: BTreeMap::new(),
            quitting: false,
        }
    }
}

/// User actions for Electron-to-native migration notices and old data cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MigrationAction {
    /// Dismiss the one-time notice that audio devices were reset to the system default.
    DismissDeviceResetNotice,
    /// Dismiss the one-time notice that Electron's `servers.json` could not be decrypted.
    DismissServersDecryptFailedNotice,
    /// Delete the recorded Electron `userData` directory (only valid when migration is `Done`).
    DeleteOldElectronData,
}

/// User and keyboard actions fed into `ClientModel::act`.
#[derive(Debug, Clone)]
pub enum Action {
    // Session
    SignIn {
        server: String,
        user: String,
        password: Secret,
    },
    RequestSignOut,
    Quit,

    // Navigation and sidebar
    SelectSidebarTab(SidebarTab),
    SetPeopleSearch(String),
    SelectDm(ChannelId),
    SelectStage,
    ToggleChannelCollapsed(ChannelId),
    OpenSettings(SettingsTab),
    SelectSettingsTab(SettingsTab),
    CloseSettings,

    // Call and rings
    JoinChannel(ChannelId),
    CallUser(ClientId),
    /// Join the channel of a screen share and watch it there.
    JoinAndWatch {
        channel: ChannelId,
        client: ClientId,
    },
    LeaveCall,
    Ring {
        channel: ChannelId,
        clients: Vec<ClientId>,
    },
    AnswerRing(ChannelId),
    DeclineRing(ChannelId),
    HideIncomingOverlay,

    // Voice toggles and levels
    ToggleMute,
    SetMuted(bool),
    ToggleDeafen,
    SetDeafened(bool),
    SetPeerAudio {
        client: ClientId,
        level: AudioLevel,
    },
    SetStreamAudio {
        client: ClientId,
        level: AudioLevel,
    },

    // Stage and tiles
    ClickTile(TileKey),
    DoubleClickTile(TileKey),
    WatchTile {
        tile: TileKey,
        on: bool,
    },
    FocusTile(TileKey),
    UnfocusTile,
    FocusClientStream(ClientId),
    ToggleStripCollapsed,
    StagePointerMoved,
    SetStageControlFocused(bool),
    /// The stage's own fullscreen: the window fullscreen and the stage alone in it.
    ToggleFullscreen,
    /// The stage alone in the window without fullscreen, with the people of the call on it.
    ToggleTheatre,
    /// Opens the video stage in a separate opaque window while leaving the main window free.
    PopOutStage,
    /// Returns the video stage from its pop-out window back into the main window.
    DockStage,
    /// Brings an open pop-out video stage window to the front.
    FocusPopOut,
    /// One step closer to the focused stream, or back; what is under `at`, 0 to 1 of the tile's width
    /// and height, stays there.
    ZoomStream {
        closer: bool,
        at: (f32, f32),
    },
    /// The zoomed stream with the upper left corner of what is shown there, 0 to 1 of the tile's
    /// width and height.
    MoveZoom {
        to: (f32, f32),
    },
    /// F11: the window's fullscreen, with the panes in it.
    ToggleWindowFullscreen,

    // Share and camera
    ToggleShare,
    OpenSharePicker {
        replacing: bool,
    },
    CloseSharePicker,
    SelectSharePickerTab(SharePickerTab),
    StartShare(ShareRequest),
    RetuneShare(ShareOptions),
    PauseShare(bool),
    StopShare,
    ToggleCamera,
    StartCamera,
    PauseCamera(bool),
    StopCamera,

    // Settings and testing
    SetAudio(AudioSettings),
    SetVideo(VideoSettings),
    SetKeys(KeySettings),
    SetSounds(SoundSettings),
    SetInterface(InterfaceSettings),
    SetChat(ChatSettings),
    SetMotion(MotionSettings),
    SetAppearance(AppearanceSettings),
    SetPlayer(PlayerSettings),
    SetGeneral(GeneralSettings),
    SetNotifications(NotificationSettings),
    SetShortcuts(Box<AppShortcutSettings>),
    /// Where the window is; `None` forgets it.
    SetWindowBounds(Option<WindowBounds>),
    /// Toggle launching Pylon on Windows sign-in.
    SetLaunchOnStartup(bool),
    SetMicTest(bool),
    ToggleMicTest,
    PreviewCue(Cue),
    ToggleCallBarExpanded,

    // Keys and capture
    KeyPressed {
        action: KeyAction,
        source: KeySource,
    },
    KeyReleased {
        action: KeyAction,
        source: KeySource,
    },
    StartKeyCapture(KeyAction),
    CancelKeyCapture,
    KeyCaptured(KeyCombo),
    ClearKey(KeyAction),
    RetryKey(KeyAction),
    /// Records new keys for a tab shortcut, or stops when it is the one being recorded. The keys
    /// come with `KeyCaptured`.
    StartShortcutCapture(AppShortcut),
    ClearShortcut(AppShortcut),

    // Menus, tooltips, dialogs, notices, recovery
    OpenMenu(OpenMenu),
    CloseMenu,
    SetTooltip(Option<String>),
    ConfirmDialog,
    CancelDialog,
    DismissNotice(u64),
    RetryVideo,
    Escape,

    // Tabs, chats, files, our profile, saved servers, and what is around the window
    Tabs(TabAction),
    Chat(ChatAction),
    /// Open the DM with somebody; it is made when there is none.
    OpenDirect(ClientId),
    Files(FileAction),
    Me(MeAction),
    Servers(ServerAction),
    Desk(DeskAction),

    // The server's administration, polls, activities, and the figures of the call
    Admin(AdminAction),
    Activity(ActivityAction),
    Poll(PollAction),
    Debug(DebugAction),
    /// Electron-to-native migration notices and cleanup.
    Migration(MigrationAction),
    /// Native auto-updater checks, downloads, install handoff, and prompt actions.
    Updater(UpdaterAction),
}
