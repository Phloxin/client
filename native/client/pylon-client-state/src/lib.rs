//! The model of the client: calls, chat and the desktop around them, all of its rules, without a
//! window, runtime, I/O, or clock.

pub mod access;
pub mod action;
mod actions;
pub mod activities;
pub mod admin;
pub mod avatars;
pub mod call;
pub mod chat;
mod chat_actions;
mod chat_events;
mod chat_state;
pub mod cues;
pub mod debug;
pub mod desktop;
pub mod embeds;
mod events;
pub mod files;
pub mod keys;
pub mod polls;
pub mod profile;
pub mod servers;
mod settle;
pub mod stream_view;
pub mod text;
mod unanswered;
pub mod updater;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{BitOr, BitOrAssign};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_call_api::{
    AccountState, CallEnd, CallPhase, CallQuality, CallState, ChannelId, ChannelKind,
    ClientCommand, ClientEvent, ClientId, Cue, DeviceState, Directory, Encryption, EventLink,
    KeyAction, KeyStatus, Listing, MicLevel, NativeSettings, RemoteVideo, Rings, ShareSource,
    ShareState, SoundApp, StoredInputMode, TileKey, TileStats, VideoSource, ViewRole, WatchState,
};
use pylon_chat_api::{ChatCommand, ChatEvent, Epoch};

pub use jiff::tz::TimeZone;

use activities::HostWindow;

pub use access::PersonRights;
pub use action::{
    Action, ChannelError, KeySource, MigrationAction, MissedCall, OpenMenu, Page, SettingsTab,
    SharePickerState, SharePickerTab, SidebarTab, TimedNotice, UiState,
};
pub use activities::{Activities, ActivityAction, ActivityEffect, ActivityEvent};
pub use admin::{Admin, AdminAction};
pub use avatars::AvatarStore;
pub use call::{
    AbsentStatus, CallBarEntry, CallButtonState, ChannelRow, ConfirmAction, ConfirmDialog,
    ConnectionBarView, ConnectionQuality, DmCall, E2eeListener, E2eeSummary, IncomingCallCard,
    MemberRow, MemberStatusIcon, MoveTargetKind, PeopleRow, PeopleSection,
};
pub use chat_actions::{ChatAction, DeskAction, TabAction};
pub use chat_events::{ARRIVAL_HOLD, DM_WAIT};
pub use chat_state::{APP_TITLE, ChatState, MENTION_MATCHES_MAX, MentionMatch};
pub use debug::{DebugAction, DebugFigures};
pub use desktop::{ActivityPlayer, DesktopRequest, FileWrite, StoredFiles, TrayState, TrayVoice};
pub use files::FileAction;
pub use polls::{PollAccess, PollAction, Polls};
pub use profile::MeAction;
pub use servers::ServerAction;
pub use settle::LAYOUT_WRITE_DELAY;
pub use stream_view::{
    FocusResolution, GRID_GAP, GridLayout, LOADING_DELAY, StageTile, StreamPartition, TilePosition,
    TileVisualState,
};
pub use text::{Banner, BannerAction, BannerKind, DeviceKind};
pub use unanswered::Sending;
pub use updater::{InstallCapability, UpdateStatus, UpdaterAction, UpdaterHost};

/// Duration that a floating notice stays visible before expiring.
pub const NOTICE_DURATION: Duration = Duration::from_secs(6);

/// Duration that stage overlay controls remain visible after pointer movement.
pub const STAGE_CHROME_DURATION: Duration = Duration::from_secs(4);

/// Duration that a voice/channel error stays under its channel row or call bar.
pub const CHANNEL_ERROR_DURATION: Duration = Duration::from_secs(10);

/// Duration that the "Rejoined after a crash" banner stays visible.
pub const REJOINED_BANNER_DURATION: Duration = Duration::from_secs(10);

/// Maximum number of floating notices shown simultaneously.
pub const MAX_NOTICES: usize = 3;

/// Bitmask of view groups that need repainting after a model transition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Changed(u32);

impl Changed {
    pub const EMPTY: Self = Self(0);
    pub const SIGN_IN: Self = Self(1 << 0);
    pub const SIDEBAR: Self = Self(1 << 1);
    pub const DOCK: Self = Self(1 << 2);
    pub const STAGE: Self = Self(1 << 3);
    pub const CALL_BAR: Self = Self(1 << 4);
    pub const OVERLAY: Self = Self(1 << 5);
    pub const SETTINGS: Self = Self(1 << 6);
    pub const METER: Self = Self(1 << 7);
    pub const BANNER: Self = Self(1 << 8);
    /// The tabs and panes, their titles and unread dots, and where the stage is mounted.
    pub const TABS: Self = Self(1 << 9);
    /// The feed of a chat on screen; `ChatState::feed_revision` says of which.
    pub const CHAT_FEED: Self = Self(1 << 10);
    /// Drafts the model replaced, reply bar, waiting files, sends on their way.
    pub const COMPOSER: Self = Self(1 << 11);
    pub const PROFILE: Self = Self(1 << 12);
    /// The Files tabs.
    pub const FILES: Self = Self(1 << 13);
    /// The server's traffic.
    pub const TRAFFIC: Self = Self(1 << 14);
    /// The bell and the inbox.
    pub const INBOX: Self = Self(1 << 15);
    /// The picture and file viewers.
    pub const VIEWER: Self = Self(1 << 16);
    /// The saved servers and the server dialog.
    pub const BOOKMARKS: Self = Self(1 << 17);
    /// Title, tray, badge, flashing and notifications: `Outcome::desktop` has what to do.
    pub const DESKTOP: Self = Self(1 << 18);
    /// Who is typing in a chat on screen.
    pub const TYPING: Self = Self(1 << 19);
    /// Roles, groups and what channels' administrators set.
    pub const ROSTER: Self = Self(1 << 20);
    /// Bans, invites, the server's own facts and settings, and the dialogs about them.
    pub const ADMIN: Self = Self(1 << 21);
    /// What plays in the chat.
    pub const PLAYER: Self = Self(1 << 22);
    /// The figures of the call's streams.
    pub const DEBUG: Self = Self(1 << 23);
    /// The activity rooms, those we are in, their windows, and the videos of the chat.
    pub const ACTIVITIES: Self = Self(1 << 24);
    pub const ALL: Self = Self(
        Self::SIGN_IN.0
            | Self::SIDEBAR.0
            | Self::DOCK.0
            | Self::STAGE.0
            | Self::CALL_BAR.0
            | Self::OVERLAY.0
            | Self::SETTINGS.0
            | Self::METER.0
            | Self::BANNER.0
            | Self::TABS.0
            | Self::CHAT_FEED.0
            | Self::COMPOSER.0
            | Self::PROFILE.0
            | Self::FILES.0
            | Self::TRAFFIC.0
            | Self::INBOX.0
            | Self::VIEWER.0
            | Self::BOOKMARKS.0
            | Self::DESKTOP.0
            | Self::TYPING.0
            | Self::ROSTER.0
            | Self::ADMIN.0
            | Self::PLAYER.0
            | Self::DEBUG.0
            | Self::ACTIVITIES.0,
    );

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl BitOr for Changed {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Changed {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Output of every model entry point: which views changed, what the program is to do, and when the
/// model next needs a `tick` due to time alone.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub changed: Changed,
    /// For the call core, in order.
    pub commands: Vec<ClientCommand>,
    /// For the chat core, in order, each with the session it belongs to.
    pub chat: Vec<(Epoch, ChatCommand)>,
    /// For the desktop, in order.
    pub desktop: Vec<DesktopRequest>,
    /// To be written, each in the place of what the file held.
    pub files: Vec<FileWrite>,
    /// For the activities, in order, each with the session it belongs to.
    pub activities: Vec<(Epoch, ActivityEffect)>,
    pub wake_at: Option<Instant>,
}

impl Outcome {
    /// Adds a later outcome to this one: what is to be done follows, and the later time to be
    /// called is the one that counts.
    pub fn then(&mut self, later: Self) {
        self.changed.insert(later.changed);
        self.commands.extend(later.commands);
        self.chat.extend(later.chat);
        self.desktop.extend(later.desktop);
        self.files.extend(later.files);
        self.activities.extend(later.activities);
        self.wake_at = later.wake_at;
    }
}

/// State slices owned by the call core, replaced whole as events arrive.
#[derive(Debug, Clone)]
pub struct CoreState {
    pub account: AccountState,
    pub directory: Arc<Directory>,
    pub call: CallState,
    pub video: Vec<RemoteVideo>,
    pub speaking: Vec<ClientId>,
    pub local_sound: bool,
    pub local_talking: bool,
    pub quality: Option<CallQuality>,
    pub encryption: Encryption,
    pub rings: Rings,
    pub devices: DeviceState,
    pub settings: Arc<NativeSettings>,
    pub share: ShareState,
    pub camera: ShareState,
    pub share_sources: Listing<ShareSource>,
    pub sound_apps: Listing<SoundApp>,
    pub mic_level: MicLevel,
    pub tile_stats: BTreeMap<TileKey, TileStats>,
    pub avatars: AvatarStore,
    pub ended: bool,
}

impl Default for CoreState {
    fn default() -> Self {
        Self {
            account: AccountState::SignedOut(None),
            directory: Arc::new(Directory::default()),
            call: CallState::default(),
            video: Vec::new(),
            speaking: Vec::new(),
            local_sound: false,
            local_talking: false,
            quality: None,
            encryption: Encryption::default(),
            rings: Rings::default(),
            devices: DeviceState::default(),
            settings: Arc::new(NativeSettings::default()),
            share: ShareState::Off,
            camera: ShareState::Off,
            share_sources: Listing::Ready(Vec::new()),
            sound_apps: Listing::Ready(Vec::new()),
            mic_level: MicLevel::default(),
            tile_stats: BTreeMap::new(),
            avatars: AvatarStore::new(),
            ended: false,
        }
    }
}

/// What the model must know and the core cannot tell it.
#[derive(Debug, Clone)]
pub struct HostState {
    pub video: VideoHost,
    pub window: WindowHost,
    pub start: StartHost,
    pub migration: MigrationHost,
    pub updater: UpdaterHost,
    pub keys: BTreeMap<KeyAction, KeyStatus>,
    /// The system's time zone. UTC until the program says.
    pub zone: jiff::tz::TimeZone,
    /// The system writes times of day with 12 hours.
    pub twelve_hour: bool,
    /// The desktop shows notifications.
    pub notifications: bool,
    /// The system has been without input for this long, when last read. `None`: not known.
    pub idle: Option<Duration>,
    /// The build we connect as, such as "0.1.9 (Linux)".
    pub app_version: Option<String>,
    /// Whether Windows launches Pylon at sign-in (`None` on other platforms or before read).
    pub launch_on_startup: Option<bool>,
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            video: VideoHost::default(),
            window: WindowHost::default(),
            start: StartHost::default(),
            migration: MigrationHost::default(),
            updater: UpdaterHost::default(),
            keys: BTreeMap::new(),
            zone: jiff::tz::TimeZone::UTC,
            twelve_hour: false,
            notifications: false,
            idle: None,
            app_version: None,
            launch_on_startup: None,
        }
    }
}

/// Video layer state reported by the host program.
#[derive(Debug, Clone)]
pub struct VideoHost {
    pub state: VideoState,
    pub layer: u32,
    pub sizes: BTreeMap<TileKey, (u32, u32)>,
}

impl Default for VideoHost {
    fn default() -> Self {
        Self {
            state: VideoState::Running,
            layer: 0,
            sizes: BTreeMap::new(),
        }
    }
}

/// Health of the native video presentation layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoState {
    Running,
    Software { reason: String },
    Restarting,
    Off { reason: String },
    SafeMode,
}

/// Window visibility and focus state reported by the host program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowHost {
    pub minimised: bool,
    pub fullscreen: bool,
    pub focused: bool,
}

/// Startup context handed in from the supervisor/worker arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartHost {
    pub rejoined_after_crash: bool,
    pub resuming_session: bool,
    pub after_crashes: Option<String>,
}

/// Electron-to-native migration notices and cleanup availability reported by the host program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationHost {
    /// Electron had a non-default audio input or output device selected; native uses system default.
    pub device_reset_notice: bool,
    /// Electron's `servers.json` could not be decrypted; the user needs to sign in again.
    pub servers_decrypt_failed_notice: bool,
    /// `true` only when migration reached `Done` and the recorded Electron profile still exists.
    pub can_delete_old_electron_data: bool,
    /// Path to the recorded Electron profile directory when cleanup is available.
    pub old_electron_data_path: Option<PathBuf>,
}

/// Updates fed from the host program around the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostChange {
    Video(VideoState),
    NewLayer,
    PictureSize(TileKey, (u32, u32)),
    Window(WindowHost),
    Start(StartHost),
    Migration(MigrationHost),
    Updater(UpdaterHost),
    Key(KeyAction, KeyStatus),
    /// The system's time zone, when it is first read and whenever it has changed.
    Zone(jiff::tz::TimeZone),
    /// Whether the system writes times of day with 12 hours.
    TwelveHour(bool),
    /// Whether the desktop shows notifications.
    Notifications(bool),
    /// The answer to `DesktopRequest::ReadIdle`.
    Idle(Option<Duration>),
    /// The build we connect as.
    AppVersion(String),
    /// Whether Windows launches Pylon at sign-in.
    LaunchOnStartup(Option<bool>),
}

/// Single source of truth for everything the call client window displays and every rule governing
/// it.
#[derive(Debug, Clone)]
pub struct ClientModel {
    pub core: CoreState,
    pub host: HostState,
    pub ui: UiState,
    pub chat: ChatState,
    /// Polls being made, voted on and looked into.
    pub polls: Polls,
    /// The activity rooms, and the videos that play in the chat.
    pub activities: Activities,
    /// Roles, groups, bans, invites and what is set of channels.
    pub admin: Admin,
    /// The figures of the call's streams.
    pub debug: DebugFigures,

    // Internal rule bookkeeping (not directly rendered by views).
    pub(crate) next_notice_id: u64,
    pub(crate) key_tracker: keys::KeyTracker,
    pub(crate) last_view_roles: Vec<(TileKey, ViewRole)>,
    pub(crate) stream_baseline_until: Option<Instant>,
    pub(crate) last_muted_warning_at: Option<Instant>,
    pub(crate) prev_channel_members: Option<(ChannelId, BTreeSet<ClientId>)>,
    pub(crate) clock_anchor: Option<(Instant, u64)>,
    pub(crate) last_shown_call_secs: Option<u64>,
    pub(crate) last_shown_ring_secs: Vec<(ChannelId, u64)>,
    pub(crate) last_ended_marker: Option<(ChannelId, CallEnd)>,
    pub(crate) loading_notified: BTreeSet<TileKey>,
    /// A microphone test, during which our own ring is dark, ran when views were last told.
    pub(crate) mic_test_seen: bool,
}

impl Default for ClientModel {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientModel {
    pub fn new() -> Self {
        Self {
            core: CoreState::default(),
            host: HostState::default(),
            ui: UiState::default(),
            chat: ChatState::default(),
            polls: Polls::default(),
            activities: Activities::default(),
            admin: Admin::default(),
            debug: DebugFigures::default(),
            next_notice_id: 1,
            key_tracker: keys::KeyTracker::new(),
            last_view_roles: Vec::new(),
            stream_baseline_until: None,
            last_muted_warning_at: None,
            prev_channel_members: None,
            clock_anchor: None,
            last_shown_call_secs: None,
            last_shown_ring_secs: Vec::new(),
            last_ended_marker: None,
            loading_notified: BTreeSet::new(),
            mic_test_seen: false,
        }
    }

    /// Creates a model with an initial wall-clock anchor `(now, unix_ms)` so ring countdowns and
    /// incoming-call chime thresholds are immediately anchored even before the first `tick`.
    pub fn new_at(now: Instant, unix_ms: u64) -> Self {
        let mut model = Self::new();
        model.clock_anchor = Some((now, unix_ms));
        model
    }

    // ── Public entry points ────────────────────────────────────────────────

    /// Takes what the files held when the program started. Before the first event.
    pub fn load(&mut self, stored: StoredFiles, now: Instant) -> Outcome {
        let at = self.unix_now(now);
        self.chat.drafts = chat::desk::DraftStore::load(stored.drafts, at);
        self.chat.bookmarks = chat::desk::Bookmarks::new(stored.bookmarks.bookmarks);
        self.chat.layouts = stored.layouts;
        self.activities.load(stored.activity_player);
        self.finish(Changed::BOOKMARKS, Vec::new(), now)
    }

    /// Applies an event emitted by the chat core, with the session it belongs to.
    pub fn chat_event(&mut self, epoch: Epoch, event: ChatEvent, now: Instant) -> Outcome {
        self.on_chat_event(epoch, event, now);
        self.finish(Changed::EMPTY, Vec::new(), now)
    }

    /// The end of every entry point: the parts are brought in step, and what they ask for is
    /// gathered.
    fn finish(
        &mut self,
        mut changed: Changed,
        mut commands: Vec<ClientCommand>,
        now: Instant,
    ) -> Outcome {
        self.close_due_polls(now);
        self.settle(now);
        self.look_at_polls(now);
        if self.mic_test_seen != self.ui.mic_test_active {
            self.mic_test_seen = self.ui.mic_test_active;
            if self.core.local_sound {
                changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
            }
        }
        let gathered = std::mem::take(&mut self.chat.gathered);
        changed.insert(gathered.changed);
        commands.extend(gathered.commands);
        self.reconcile_view_roles(&mut commands);
        self.follow_debug(&mut commands);
        Outcome {
            changed,
            commands,
            chat: gathered.chat,
            desktop: gathered.desktop,
            files: gathered.files,
            activities: self.activities.take_effects(),
            wake_at: self.compute_wake_at(now),
        }
    }

    /// Applies an event emitted by the call core.
    pub fn event(&mut self, event: ClientEvent, now: Instant) -> Outcome {
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();

        match event {
            ClientEvent::Account(account) => {
                self.on_account(account, now, &mut changed, &mut commands);
            }
            ClientEvent::Directory(directory) => {
                let prev = Arc::clone(&self.core.directory);
                let joined = self.on_directory(directory, &mut changed, &mut commands);
                self.on_directory_changed(&prev, now);
                if let Some((channel, joined)) = joined {
                    self.tell_joined(&joined, &channel);
                }
            }
            ClientEvent::Call(call) => {
                self.on_call(call, now, &mut changed, &mut commands);
            }
            ClientEvent::Video(videos) => {
                self.on_video(videos, now, &mut changed, &mut commands);
            }
            ClientEvent::Speaking(speaking) => {
                if self.core.speaking != speaking {
                    self.core.speaking = speaking;
                    changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
                }
            }
            ClientEvent::LocalSound(on) => {
                if self.core.local_sound != on {
                    self.core.local_sound = on;
                    changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
                }
            }
            ClientEvent::LocalTalking(talking) => {
                self.on_local_talking(talking, now, &mut changed, &mut commands);
            }
            ClientEvent::Quality(quality) => {
                if self.core.quality != quality {
                    self.core.quality = quality;
                    changed.insert(Changed::DOCK);
                    if matches!(self.ui.open_menu, Some(OpenMenu::ConnectionPopover)) {
                        changed.insert(Changed::OVERLAY);
                    }
                }
            }
            ClientEvent::Encryption(encryption) => {
                if self.core.encryption != encryption {
                    self.core.encryption = encryption;
                    changed.insert(Changed::DOCK);
                    if matches!(self.ui.open_menu, Some(OpenMenu::ConnectionPopover)) {
                        changed.insert(Changed::OVERLAY);
                    }
                }
            }
            ClientEvent::Rings(rings) => {
                self.on_rings(rings, now, &mut changed, &mut commands);
            }
            ClientEvent::Devices(devices) => {
                self.on_devices(devices, now, &mut changed);
            }
            ClientEvent::Settings(settings) => {
                self.on_settings(settings, &mut changed, &mut commands);
            }
            ClientEvent::Share(share) => {
                self.on_share(VideoSource::Screen, share, now, &mut changed, &mut commands);
            }
            ClientEvent::Camera(camera) => {
                self.on_share(
                    VideoSource::Camera,
                    camera,
                    now,
                    &mut changed,
                    &mut commands,
                );
            }
            ClientEvent::ShareSources(listing) => {
                self.core.share_sources = listing;
                changed.insert(Changed::OVERLAY);
            }
            ClientEvent::SoundApps(listing) => {
                self.core.sound_apps = listing;
                changed.insert(Changed::OVERLAY);
            }
            ClientEvent::MicLevel(level) => {
                if self.core.mic_level != level {
                    self.core.mic_level = level;
                    changed.insert(Changed::METER);
                }
            }
            ClientEvent::TileStats(stats) => {
                let mut next = BTreeMap::new();
                for s in stats {
                    next.insert(s.tile.clone(), s);
                }
                if self.core.tile_stats != next {
                    self.core.tile_stats = next;
                    changed.insert(Changed::STAGE);
                    if matches!(self.ui.open_menu, Some(OpenMenu::TileMenu(_))) {
                        changed.insert(Changed::OVERLAY);
                    }
                }
            }
            ClientEvent::ChannelChanged { from, to, by } => {
                self.on_channel_changed(from, to, by, now, &mut changed, &mut commands);
            }
            ClientEvent::VoiceTransition {
                client,
                from,
                to,
                reason,
            } => {
                if let Some((channel, joined)) =
                    self.on_voice_transition(client, from, to, reason, &mut commands)
                {
                    self.tell_joined(&[joined], &channel);
                }
            }
            ClientEvent::Avatar {
                client,
                source,
                bytes,
            } => {
                self.core.avatars.apply_avatar(client, source, bytes);
                changed.insert(
                    Changed::SIDEBAR | Changed::STAGE | Changed::CALL_BAR | Changed::OVERLAY,
                );
            }
            ClientEvent::Notice(notice) => {
                self.on_notice(notice, now, &mut changed, &mut commands);
            }
            ClientEvent::VideoOutputLost(_reason) => {
                changed.insert(Changed::STAGE | Changed::BANNER);
            }
            ClientEvent::DebugStats(stats) => self.on_debug_stats(&stats, now),
            ClientEvent::Heartbeat => {}
            ClientEvent::Ended => {
                self.core.ended = true;
            }
        }

        self.finish(changed, commands, now)
    }

    /// Applies a host-side change (video layer, window state, startup flags, keybind status).
    pub fn host(&mut self, change: HostChange, now: Instant) -> Outcome {
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();

        match change {
            HostChange::Video(state) => {
                if self.host.video.state != state {
                    self.host.video.state = state;
                    changed.insert(Changed::STAGE | Changed::BANNER);
                }
            }
            HostChange::NewLayer => {
                self.host.video.layer = self.host.video.layer.saturating_add(1);
                // Always mark STAGE so cached views re-run their hole placement closure.
                changed.insert(Changed::STAGE);
            }
            HostChange::PictureSize(tile, size) => {
                self.host.video.sizes.insert(tile.clone(), size);
                self.ui.loading_since.remove(&tile);
                self.loading_notified.remove(&tile);
                // Always mark STAGE so cached views repaint letterbox bands and hole placement.
                changed.insert(Changed::STAGE);
            }
            HostChange::Window(window) => {
                let prev = self.host.window;
                self.host.window = window;
                if prev.minimised != window.minimised {
                    changed.insert(Changed::STAGE);
                }
                if prev.fullscreen != window.fullscreen {
                    self.ui.want_fullscreen = window.fullscreen;
                    changed.insert(
                        Changed::STAGE
                            | Changed::SIDEBAR
                            | Changed::DOCK
                            | Changed::CALL_BAR
                            | Changed::BANNER,
                    );
                }
                if prev.focused && !window.focused {
                    let effect = self.key_tracker.on_window_blur(
                        self.core.settings.audio.input_mode,
                        self.in_call(),
                        self.ui.ptt_active,
                    );
                    self.apply_key_effect(effect, &mut changed, &mut commands);
                }
                if self.ui.stage_only && prev.fullscreen && !window.fullscreen {
                    // Left from outside: the desktop's own way out of fullscreen.
                    self.ui.stage_only = false;
                    changed.insert(Changed::TABS);
                }
                if prev.fullscreen && !window.fullscreen {
                    self.uncover_window(HostWindow::Main);
                }
                if !prev.focused && window.focused {
                    self.focus_gained();
                }
                if !prev.minimised && window.minimised {
                    self.flush_files(now);
                }
            }
            HostChange::Start(start) => {
                if start.rejoined_after_crash {
                    self.ui.rejoined_banner_until = Some(now + REJOINED_BANNER_DURATION);
                } else {
                    self.ui.rejoined_banner_until = None;
                }
                if start.after_crashes.is_some()
                    || start.resuming_session != self.host.start.resuming_session
                    || start.rejoined_after_crash != self.host.start.rejoined_after_crash
                {
                    changed.insert(Changed::SIGN_IN);
                }
                self.host.start = start;
                changed.insert(Changed::BANNER);
            }
            HostChange::Migration(migration) => {
                if self.host.migration != migration {
                    self.host.migration = migration;
                    changed.insert(Changed::SETTINGS | Changed::BANNER | Changed::SIGN_IN);
                }
            }
            HostChange::Updater(updater) => {
                if self.host.updater != updater {
                    self.host.updater = updater;
                    changed.insert(Changed::SETTINGS | Changed::OVERLAY | Changed::BANNER);
                }
            }
            HostChange::LaunchOnStartup(enabled) => {
                if self.host.launch_on_startup != enabled {
                    self.host.launch_on_startup = enabled;
                    changed.insert(Changed::SETTINGS);
                }
            }
            HostChange::Key(action, status) => {
                let prev = self.host.keys.get(&action);
                if prev != Some(&status) {
                    self.host.keys.insert(action, status);
                    changed.insert(Changed::SETTINGS);
                }
            }
            HostChange::Zone(zone) => {
                if self.host.zone != zone {
                    self.host.zone = zone;
                    self.times_changed();
                }
            }
            HostChange::TwelveHour(on) => {
                let before = self.uses_12_hours();
                self.host.twelve_hour = on;
                if before != self.uses_12_hours() {
                    self.times_changed();
                }
            }
            HostChange::Notifications(on) => {
                if self.host.notifications != on {
                    self.host.notifications = on;
                    changed.insert(Changed::SETTINGS);
                }
            }
            HostChange::Idle(idle) => self.on_idle(idle, now),
            HostChange::AppVersion(version) => self.host.app_version = Some(version),
        }

        self.finish(changed, commands, now)
    }

    /// Applies a user or keyboard action.
    pub fn act(&mut self, action: Action, now: Instant) -> Outcome {
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();

        self.dispatch_action(action, now, &mut changed, &mut commands);
        self.finish(changed, commands, now)
    }

    /// Advances time-driven state (expiries, loading thresholds, stage chrome auto-hide, and
    /// visible 1-second counters). Reports `Changed::EMPTY` when nothing visible changed.
    pub fn tick(&mut self, now: Instant, unix_ms: u64) -> Outcome {
        self.clock_anchor = Some((now, unix_ms));
        let mut changed = Changed::EMPTY;

        // 1. Notices (6 s)
        let notices_before = self.ui.notices.len();
        self.ui.notices.retain(|n| now < n.expires_at);
        if self.ui.notices.len() != notices_before {
            changed.insert(Changed::OVERLAY);
        }

        // 2. Channel errors (10 s)
        let errors_before = self.ui.channel_errors.len();
        self.ui.channel_errors.retain(|_, err| now < err.expires_at);
        if self.ui.channel_errors.len() != errors_before {
            changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
        }

        // 3. Rejoined-after-crash banner (10 s)
        if self
            .ui
            .rejoined_banner_until
            .is_some_and(|until| now >= until)
        {
            self.ui.rejoined_banner_until = None;
            changed.insert(Changed::BANNER);
        }

        // 4. Stage controls auto-hide (4 s, held open while a menu or stage control is active)
        if self.ui.stage_chrome_visible
            && self.ui.open_menu.is_none()
            && !self.ui.stage_control_focused
            && self
                .ui
                .stage_chrome_hide_at
                .is_some_and(|hide_at| now >= hide_at)
        {
            self.ui.stage_chrome_visible = false;
            self.ui.stage_chrome_hide_at = None;
            changed.insert(Changed::STAGE);
        }

        // 5. Tile "Loading…" threshold (500 ms)
        self.check_loading_threshold(now, &mut changed);

        // 6. Visible 1-second call timer (only when in a DM call whose call bar is shown)
        let visible_call_secs = self.visible_call_elapsed_secs(now);
        if visible_call_secs != self.last_shown_call_secs {
            self.last_shown_call_secs = visible_call_secs;
            if visible_call_secs.is_some() {
                changed.insert(Changed::CALL_BAR);
            }
        }

        // 7. Visible incoming ring countdowns
        let ring_secs: Vec<(ChannelId, u64)> = if self.ui.hide_incoming_overlay {
            Vec::new()
        } else {
            self.core
                .rings
                .incoming
                .iter()
                .map(|r| {
                    (
                        r.channel.clone(),
                        r.deadline_unix_ms.saturating_sub(unix_ms).div_ceil(1000),
                    )
                })
                .collect()
        };
        if ring_secs != self.last_shown_ring_secs {
            let had_or_has = !ring_secs.is_empty() || !self.last_shown_ring_secs.is_empty();
            self.last_shown_ring_secs = ring_secs;
            if had_or_has {
                changed.insert(Changed::OVERLAY);
            }
        }

        self.finish(changed, Vec::new(), now)
    }

    /// Returns the tiles currently laid out on the stage in drawing order (main area, then
    /// thumbnail strip when expanded). Returns empty when no stage is visible or video is off.
    pub fn laid_out(&self) -> Vec<TileKey> {
        if !self.is_stage_video_visible() {
            return Vec::new();
        }
        let tiles = self.all_tiles();
        if tiles.is_empty() {
            return Vec::new();
        }
        let watched = self.watched_tiles();
        let focus =
            stream_view::resolve_stream_focus(&tiles, self.ui.selected_tile.as_ref(), &watched);
        let partition =
            stream_view::partition_stream_view(&tiles, &watched, focus.focused.as_ref());

        let mut out = partition.main;
        if !self.ui.strip_collapsed {
            out.extend(partition.strip);
        }
        out
    }

    /// Returns whether the display should be kept awake: either an active call has an unpaused
    /// received remote video picture laid out in an unminimised (or popped-out) window, or an
    /// activity or video is fullscreen in an unminimised main window or a pop-out window.
    pub fn keeps_display_awake(&self) -> bool {
        let main_fullscreen =
            !self.host.window.minimised && self.activities.fullscreen(HostWindow::Main).is_some();
        let popout_fullscreen = self
            .activities
            .popouts()
            .keys()
            .any(|&id| self.activities.fullscreen(HostWindow::Popout(id)).is_some());
        if main_fullscreen || popout_fullscreen {
            return true;
        }
        if !self.in_call() || (self.host.window.minimised && !self.ui.popped_out) {
            return false;
        }
        let laid_out = self.laid_out();
        if laid_out.is_empty() {
            return false;
        }
        laid_out.iter().any(|tile| {
            self.core.video.iter().any(|rv| {
                &rv.tile == tile && !rv.paused && rv.watch == WatchState::Yes && rv.sink.is_some()
            })
        })
    }

    // ── Read-only queries and view projections ─────────────────────────────

    /// Our own client id when signed in.
    pub fn self_id(&self) -> Option<&ClientId> {
        match &self.core.account {
            AccountState::Online { me, .. } => Some(me),
            _ => None,
        }
    }

    /// Connected server host string when signed in.
    pub fn server_host(&self) -> Option<&str> {
        match &self.core.account {
            AccountState::Online { server, .. } => Some(server.as_str()),
            _ => None,
        }
    }

    /// Whether the event socket link is currently connected.
    pub fn is_link_connected(&self) -> bool {
        matches!(
            self.core.account,
            AccountState::Online {
                link: EventLink::Connected,
                ..
            }
        )
    }

    /// Whether any call session exists (joining, connected, switching, or reconnecting).
    pub fn in_call(&self) -> bool {
        matches!(
            self.core.call.phase,
            CallPhase::Joining { .. }
                | CallPhase::Connected { .. }
                | CallPhase::Switching { .. }
                | CallPhase::Reconnecting { .. }
        )
    }

    /// Whether the call is currently connected (able to start shares/cameras/rings).
    pub fn is_connected_call(&self) -> bool {
        matches!(self.core.call.phase, CallPhase::Connected { .. })
    }

    /// Whether `Leave` may be sent (in a call and not already leaving).
    pub fn can_leave_call(&self) -> bool {
        self.in_call()
    }

    /// Active channel id when joined or reconnecting (the channel whose room we currently occupy).
    pub fn active_channel(&self) -> Option<&ChannelId> {
        phase_active_channel(&self.core.call.phase)
    }

    /// Whether we are connected to `channel`.
    pub fn is_connected_to(&self, channel: &ChannelId) -> bool {
        matches!(&self.core.call.phase, CallPhase::Connected { channel: ch } if ch == channel)
    }

    /// Whether `channel` is a direct-message channel in the current directory.
    pub fn is_dm_channel(&self, channel: &ChannelId) -> bool {
        self.core
            .directory
            .channels
            .iter()
            .any(|c| &c.id == channel && c.kind == ChannelKind::Direct)
    }

    /// Whether a client's speaking ring should light up in `channel_id`.
    ///
    /// Other people's speaking rings show only in our joined channel and are hidden while we are
    /// deafened. Our own speaking ring follows `local_sound` when we are unmuted, undeafened, and
    /// not running microphone test playback.
    pub fn is_client_speaking_in(&self, client: &ClientId, channel_id: &ChannelId) -> bool {
        if self.active_channel() != Some(channel_id) {
            return false;
        }
        if self.self_id() == Some(client) {
            return self.core.local_sound
                && !self.core.call.muted
                && !self.core.call.deafened
                && !self.core.call.server_deafened
                && !self.ui.mic_test_active;
        }
        if self.effective_deafened() {
            return false;
        }
        self.core.speaking.contains(client)
    }

    /// Whether audio output is effectively deafened (by us or by the server).
    pub fn effective_deafened(&self) -> bool {
        self.core.call.deafened || self.core.call.server_deafened
    }

    /// Whether push-to-talk or toggle-to-talk is selected without a talk key assigned.
    pub fn needs_talk_key_warning(&self) -> bool {
        matches!(
            self.core.settings.audio.input_mode,
            StoredInputMode::PushToTalk | StoredInputMode::ToggleToTalk
        ) && self.core.settings.keys.talk.is_none()
    }

    /// Sorted list of all live tiles in the active call (empty while switching or outside a call).
    pub fn all_tiles(&self) -> Vec<TileKey> {
        if !matches!(
            self.core.call.phase,
            CallPhase::Connected { .. } | CallPhase::Reconnecting { .. }
        ) {
            return Vec::new();
        }
        stream_view::collect_call_tiles(
            &self.core.video,
            &self.core.share,
            &self.core.camera,
            self.self_id(),
        )
    }

    /// Set of tiles currently watched (remote `Asked`/`Yes` plus own preview-enabled tiles).
    pub fn watched_tiles(&self) -> BTreeSet<TileKey> {
        if !matches!(
            self.core.call.phase,
            CallPhase::Connected { .. } | CallPhase::Reconnecting { .. }
        ) {
            return BTreeSet::new();
        }
        stream_view::watched_tiles(
            &self.core.video,
            &self.core.share,
            &self.core.camera,
            self.self_id(),
            &self.ui.self_preview_enabled,
        )
    }

    /// Current stage focus resolution.
    pub fn focus_resolution(&self) -> FocusResolution {
        let tiles = self.all_tiles();
        let watched = self.watched_tiles();
        stream_view::resolve_stream_focus(&tiles, self.ui.selected_tile.as_ref(), &watched)
    }

    /// Current stage partition into main area and thumbnail strip.
    pub fn stream_partition(&self) -> StreamPartition {
        let tiles = self.all_tiles();
        let watched = self.watched_tiles();
        let focus =
            stream_view::resolve_stream_focus(&tiles, self.ui.selected_tile.as_ref(), &watched);
        stream_view::partition_stream_view(&tiles, &watched, focus.focused.as_ref())
    }

    /// Builds stage tile descriptors ready for rendering.
    pub fn stage_tiles(&self, now: Instant) -> Vec<StageTile> {
        let tiles = self.all_tiles();
        let watched = self.watched_tiles();
        let me = self.self_id();
        let host_key = self.server_host().unwrap_or("");
        let video_off = matches!(
            self.host.video.state,
            VideoState::Off { .. } | VideoState::SafeMode
        );
        let active_ch = self.active_channel();

        tiles
            .into_iter()
            .map(|key| {
                let is_self = me == Some(&key.client);
                let client_info = self.core.directory.clients.get(&key.client);
                let name = if is_self {
                    "You".into()
                } else {
                    client_info
                        .map(|c| c.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| "Unknown".into())
                };
                let avatar = client_info.and_then(|c| c.avatar.clone());
                let is_watched = watched.contains(&key);
                let viewer_count = active_ch
                    .and_then(|ch| {
                        self.core
                            .directory
                            .streams
                            .iter()
                            .find(|s| &s.channel == ch && s.owner == key.client)
                            .map(|s| s.viewers.len())
                    })
                    .unwrap_or(0);

                if is_self {
                    let state = match key.source {
                        VideoSource::Screen => &self.core.share,
                        VideoSource::Camera => &self.core.camera,
                    };
                    let (paused, sink, codec) = match state {
                        ShareState::Live {
                            paused,
                            preview,
                            codec,
                            ..
                        } => (*paused, *preview, Some(codec.clone())),
                        _ => (false, None, None),
                    };
                    let visual = if video_off {
                        TileVisualState::VideoOff
                    } else if !is_watched {
                        TileVisualState::Unwatched
                    } else if paused {
                        TileVisualState::Paused
                    } else {
                        TileVisualState::Playing
                    };
                    StageTile {
                        key,
                        is_self: true,
                        name,
                        avatar,
                        sink,
                        watched: is_watched,
                        paused,
                        visual,
                        audio_muted: false,
                        viewer_count,
                        codec,
                    }
                } else {
                    let rv = self.core.video.iter().find(|v| v.tile == key);
                    let (sink, paused, codec, visual) = match rv {
                        Some(rv) => {
                            let has_size = self.host.video.sizes.contains_key(&key);
                            let loading = self.ui.loading_since.get(&key).copied();
                            let v = stream_view::remote_tile_visual_state(
                                rv, video_off, has_size, loading, now,
                            );
                            (rv.sink, rv.paused, rv.codec.clone(), v)
                        }
                        None => (None, false, None, TileVisualState::Unwatched),
                    };
                    let audio_muted = key.source == VideoSource::Screen
                        && self
                            .core
                            .settings
                            .stream_audio(host_key, key.client.as_str())
                            .muted;
                    StageTile {
                        key,
                        is_self: false,
                        name,
                        avatar,
                        sink,
                        watched: is_watched,
                        paused,
                        visual,
                        audio_muted,
                        viewer_count,
                        codec,
                    }
                }
            })
            .collect()
    }

    /// Top-priority banner currently visible, if any.
    pub fn active_banner(&self, now: Instant) -> Option<Banner> {
        text::active_banner(self, now)
    }

    /// Voice connection bar projection, if in a call.
    pub fn connection_bar(&self) -> Option<ConnectionBarView> {
        call::connection_bar_view(self)
    }

    /// Sidebar voice channel rows.
    pub fn channel_rows(&self, now: Instant) -> Vec<ChannelRow> {
        let mut rows = call::channel_rows(self, now);
        rows.retain(|row| self.sees(&row.id));
        rows
    }

    /// Sidebar people rows.
    pub fn people_rows(&self) -> Vec<PeopleRow> {
        self.filter_people(call::people_rows(self))
    }

    /// DM call bar participant entries for `channel`.
    pub fn call_bar_entries(&self, channel: &ChannelId) -> Vec<CallBarEntry> {
        call::call_bar_entries(self, channel)
    }

    /// Call button state for a DM channel.
    pub fn dm_call_button_state(&self, channel: &ChannelId) -> CallButtonState {
        call::dm_call_button_state(self, channel)
    }

    /// Whether a direct chat has a call, and whether we are in it.
    pub fn dm_call(&self, channel: &ChannelId) -> Option<DmCall> {
        call::dm_call(self, channel)
    }

    /// Elapsed call timer string (`m:ss` or `h:mm:ss`) for a DM call we are in, or `None`.
    pub fn dm_call_elapsed_text(&self, channel: &ChannelId, now: Instant) -> Option<String> {
        if self.active_channel() != Some(channel) {
            return None;
        }
        let joined_at = self.ui.call_joined_at?;
        Some(call::format_elapsed(
            now.saturating_duration_since(joined_at).as_secs(),
        ))
    }

    /// Incoming call cards for the overlay.
    pub fn incoming_call_cards(&self, unix_ms: u64) -> Vec<IncomingCallCard> {
        call::incoming_call_cards(self, unix_ms)
    }

    /// Error text currently displayed under a channel row or DM call bar, if not expired.
    pub fn channel_error(&self, channel: &ChannelId, now: Instant) -> Option<&str> {
        self.ui
            .channel_errors
            .get(channel)
            .filter(|e| now < e.expires_at)
            .map(|e| e.text.as_str())
    }

    /// Desired fullscreen state (`app.rs` syncs the OS window when this differs from
    /// `host.window.fullscreen`).
    pub fn wants_fullscreen(&self) -> bool {
        self.ui.want_fullscreen
    }

    // ── Shared crate-internal helpers ──────────────────────────────────────

    pub(crate) fn is_self_tile(&self, tile: &TileKey) -> bool {
        self.self_id() == Some(&tile.client)
    }

    pub(crate) fn is_stage_video_visible(&self) -> bool {
        if matches!(
            self.host.video.state,
            VideoState::Off { .. } | VideoState::SafeMode | VideoState::Restarting
        ) {
            return false;
        }
        if self.ui.popped_out {
            return self.stage_owner() == Some(chat::layout::StageOwner::PoppedOut);
        }
        if self.host.window.minimised {
            return false;
        }
        if matches!(self.ui.page, Page::Settings | Page::SignIn) {
            return false;
        }
        if self.activity_covers_window() {
            return false;
        }
        self.stage_owner().is_some()
    }

    pub(crate) fn reconcile_view_roles(&mut self, commands: &mut Vec<ClientCommand>) {
        if !self.in_call() {
            self.last_view_roles.clear();
            return;
        }
        let tiles = self.all_tiles();
        let watched = self.watched_tiles();
        let focus =
            stream_view::resolve_stream_focus(&tiles, self.ui.selected_tile.as_ref(), &watched);
        let partition =
            stream_view::partition_stream_view(&tiles, &watched, focus.focused.as_ref());
        let roles = stream_view::compute_view_roles(
            self.is_stage_video_visible(),
            &partition,
            focus.focused.as_ref(),
            self.ui.strip_collapsed,
            &watched,
        );

        if roles != self.last_view_roles {
            self.last_view_roles = roles.clone();
            commands.push(ClientCommand::SetViewRoles(roles));
        }
    }

    pub(crate) fn emit_cue(&self, cue: Cue, commands: &mut Vec<ClientCommand>) {
        if self.cue_may_play(cue) {
            commands.push(ClientCommand::PlayCue(cue));
        }
    }

    pub(crate) fn push_notice(&mut self, text: String, now: Instant) {
        let id = self.next_notice_id;
        self.next_notice_id = self.next_notice_id.saturating_add(1);
        self.ui.notices.push(TimedNotice {
            id,
            text,
            expires_at: now + NOTICE_DURATION,
        });
        while self.ui.notices.len() > MAX_NOTICES {
            self.ui.notices.remove(0);
        }
    }

    pub(crate) fn estimated_unix_ms(&self, now: Instant) -> Option<u64> {
        let (anchor_instant, anchor_unix_ms) = self.clock_anchor?;
        let elapsed_ms = now.saturating_duration_since(anchor_instant).as_millis() as u64;
        Some(anchor_unix_ms.saturating_add(elapsed_ms))
    }

    fn visible_call_elapsed_secs(&self, now: Instant) -> Option<u64> {
        let active_ch = self.active_channel()?;
        let joined_at = self.ui.call_joined_at?;
        if self.shows_call_bar_of(active_ch) {
            Some(now.saturating_duration_since(joined_at).as_secs())
        } else {
            None
        }
    }

    fn check_loading_threshold(&mut self, now: Instant, changed: &mut Changed) {
        for (tile, &started) in &self.ui.loading_since {
            if now.saturating_duration_since(started) >= LOADING_DELAY
                && self.loading_notified.insert(tile.clone())
            {
                changed.insert(Changed::STAGE);
            }
        }
    }

    fn compute_wake_at(&self, now: Instant) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |t: Instant| {
            earliest = Some(match earliest {
                Some(cur) => cur.min(t),
                None => t,
            });
        };

        for notice in &self.ui.notices {
            if notice.expires_at > now {
                consider(notice.expires_at);
            }
        }
        for err in self.ui.channel_errors.values() {
            if err.expires_at > now {
                consider(err.expires_at);
            }
        }
        if let Some(until) = self.ui.rejoined_banner_until
            && until > now
        {
            consider(until);
        }
        if self.ui.stage_chrome_visible
            && self.ui.open_menu.is_none()
            && !self.ui.stage_control_focused
            && let Some(hide_at) = self.ui.stage_chrome_hide_at
            && hide_at > now
        {
            consider(hide_at);
        }
        for &started in self.ui.loading_since.values() {
            let due = started + LOADING_DELAY;
            if due > now {
                consider(due);
            }
        }
        if self.stage_only_without_stream()
            && let Some(until) = self.stream_baseline_until
            && until > now
        {
            consider(until);
        }
        if let Some(due) = self.chat_wake_at(now) {
            consider(due);
        }
        if let Some(due) = self.poll_wake_at(now) {
            consider(due);
        }
        if let Some(due) = self.activity_wake_at() {
            consider(due);
        }

        earliest
    }
}

pub(crate) fn phase_active_channel(phase: &CallPhase) -> Option<&ChannelId> {
    match phase {
        CallPhase::Connected { channel } | CallPhase::Reconnecting { channel } => Some(channel),
        _ => None,
    }
}
