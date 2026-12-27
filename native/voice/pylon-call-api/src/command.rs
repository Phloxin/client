use serde::{Deserialize, Serialize};

use crate::{
    AppShortcutSettings, AppearanceSettings, AudioLevel, AudioSettings, ChannelId, ChatSettings,
    ClientId, GeneralSettings, InterfaceSettings, KeySettings, MotionSettings,
    NotificationSettings, PlayerSettings, Secret, ShareOptions, ShareRequest, SoundSettings,
    TileKey, VideoSettings, ViewRole, WindowBounds,
};

#[derive(Debug, Clone)]
pub enum ClientCommand {
    SignIn {
        server: String,
        user: String,
        password: Secret,
    },
    /// A restarted worker: the supervisor's token, and the call to go back to.
    ResumeSession {
        server: String,
        refresh_token: Secret,
        call: Option<ResumeCall>,
    },
    SignOut,
    Shutdown,

    /// From no call, or a switch. A DM's channel starts or joins its call.
    Join(ChannelId),
    /// Makes or finds the 1:1 DM, then joins it.
    CallUser(ClientId),
    Leave,
    Ring {
        channel: ChannelId,
        clients: Vec<ClientId>,
    },
    DeclineRing(ChannelId),

    SetMuted(bool),
    SetDeafened(bool),
    SetPttActive(bool),
    SetPeerAudio {
        client: ClientId,
        level: AudioLevel,
    },
    SetStreamAudio {
        client: ClientId,
        level: AudioLevel,
    },

    /// With our own `TileKey` it means the preview of our share or camera. A tile whose source is
    /// not there yet is kept and watched when it comes.
    Watch {
        tile: TileKey,
        on: bool,
    },
    /// The whole assignment; a tile not named is `Hidden`. Our own tile `Hidden`: its preview
    /// takes no pictures.
    SetViewRoles(Vec<(TileKey, ViewRole)>),
    /// The video layer was replaced: received video starts again on the output the builder gives
    /// now. Every sink comes back under a new id.
    RestartVideo,
    /// The system woke from sleep (GPUI's `App::on_system_wake`).
    SystemWake,

    /// Fetch a client's avatar image bytes through the authenticated session.
    FetchAvatar {
        client: ClientId,
        source: String,
    },

    /// A whole section; the core applies what differs.
    SetAudio(AudioSettings),
    /// A whole section; the core applies what differs.
    SetVideo(VideoSettings),
    /// A whole section; the core applies what differs.
    SetKeys(KeySettings),
    /// A whole section; the core applies what differs.
    SetSounds(SoundSettings),
    /// A whole section; the core applies what differs.
    SetInterface(InterfaceSettings),
    /// A whole section.
    SetChat(ChatSettings),
    /// A whole section.
    SetMotion(MotionSettings),
    /// A whole section.
    SetAppearance(AppearanceSettings),
    /// A whole section.
    SetPlayer(PlayerSettings),
    /// A whole section.
    SetGeneral(GeneralSettings),
    /// A whole section. Another sound pack is what the next cue plays from, in a call too.
    SetNotifications(NotificationSettings),
    /// A whole section.
    SetShortcuts(Box<AppShortcutSettings>),
    /// `None` forgets where the window was.
    SetWindowBounds(Option<WindowBounds>),
    /// `MicLevel` events while on: from the call, or from a microphone opened for it.
    SetLevelMeter(bool),
    /// `DebugStats` events while on: what each stream of the call is doing.
    SetDebugStats(bool),
    SetMicTest(bool),
    PlayCue(Cue),

    /// True: list what can be shared and keep the list fresh until false (Windows).
    ListShareSources(bool),
    /// The same for the programs whose sound a share can carry.
    ListSoundApps(bool),
    /// While a share is live this changes what is shared: the old share goes on until the new one
    /// is live and then ends; if the new one is refused or cancelled, the old one stays.
    StartShare(ShareRequest),
    /// Applied to the running share; the stream and its viewers stay.
    RetuneShare(ShareOptions),
    PauseShare(bool),
    StopShare,
    StartCamera,
    PauseCamera(bool),
    StopCamera,
}

/// The call a restarted worker goes back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeCall {
    pub channel: ChannelId,
    pub muted: bool,
    pub deafened: bool,
    pub watched: Vec<TileKey>,
}

/// The sounds the client plays, and the rows its notification settings are kept by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cue {
    ChannelSwitched,
    TakenOut,
    SomeoneJoined,
    SomeoneLeft,
    MicMuted,
    MicUnmuted,
    SoundMuted,
    SoundUnmuted,
    StreamStarted,
    StreamStopped,
    IncomingCall,
    MissedCall,
    TalkingWhileMuted,
    Gagged,
    Ungagged,
    Connected,
    Disconnected,
    ConnectionLost,
    /// Somebody else's message in a chat that is on screen.
    MessageReceived,
    MessageSent,
    Poked,
    AwayOn,
    AwayOff,
    ChannelCreated,
    ChannelEdited,
    ChannelDeleted,
    /// The voice channel we are in was edited by somebody else.
    YourChannelEdited,
    YouKickedServer,
    YouWereBanned,
    /// Somebody was taken out of the voice channel we are in.
    SomeoneKickedChannel,
    SomeoneKickedServer,
    SomeoneBanned,
    Error,
    InsufficientPermissions,
    ChannelMoved,
    /// A card is dealt or turned over, in an activity that is on screen, as are the next three.
    ActivityCardDeal,
    /// One is passed on or thrown away.
    ActivityCardSlide,
    ActivityCardShuffle,
    /// One is played onto the pile.
    ActivityCardPlace,
    /// A moderator moved us to another channel.
    YouWereMoved,
    /// A moderator moved somebody into our channel.
    SomeoneMovedIn,
    /// A moderator moved somebody out of our channel.
    SomeoneMovedOut,
    /// Somebody in our channel lost connection.
    SomeoneConnectionLost,
}
