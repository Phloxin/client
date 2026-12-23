use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use pylon_call_api::{
    AudioLevel, AudioSettings, ChannelId, ClientId, Cue, InterfaceSettings, KeyAction, KeyCombo,
    KeySettings, Secret, ShareOptions, ShareRequest, SoundSettings, TileKey, VideoSettings,
    VideoSource,
};

use crate::call::ConfirmDialog;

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
    CallPage(ChannelId),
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
}

/// One transient notice displayed at the bottom right of the stage (5 s lifetime).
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
    pub return_page: Page,
    pub sidebar_tab: SidebarTab,
    pub settings_tab: SettingsTab,
    pub people_search: String,
    pub selected_dm: Option<ChannelId>,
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
            return_page: Page::Stage,
            sidebar_tab: SidebarTab::Channels,
            settings_tab: SettingsTab::Audio,
            people_search: String::new(),
            selected_dm: None,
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
            rejoined_banner_until: None,
            call_joined_at: None,
            loading_since: BTreeMap::new(),
            self_preview_enabled: BTreeMap::new(),
            quitting: false,
        }
    }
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
    ToggleFullscreen,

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

    // Menus, tooltips, dialogs, notices, recovery
    OpenMenu(OpenMenu),
    CloseMenu,
    SetTooltip(Option<String>),
    ConfirmDialog,
    CancelDialog,
    DismissNotice(u64),
    RetryVideo,
    Escape,
}
