// Headless voice and video call orchestration shared by `pylon-voice-cli` and `pylon-native-viewer`.

pub mod allocator;
pub mod api;
pub mod args;
pub mod attenuation;
pub mod audio;
pub mod auth;
mod camera;
mod capture;
pub mod client;
pub mod cues;
mod debug_stats;
mod dial;
pub mod directory;
mod e2ee;
pub mod event_bus;
mod events;
pub mod idle_audio;
mod media;
mod mic;
mod net;
mod net_watch;
mod path;
mod pickers;
mod preview;
mod report;
pub mod rings;
mod session;
pub mod settings;
pub mod settings_store;
mod share;
mod sinks;
mod timers;
pub mod transports;
mod uplink;
mod video_caps;
pub mod view_roles;
mod watch;

use std::{
    collections::HashMap,
    fmt,
    io::IsTerminal,
    path::PathBuf,
    pin::pin,
    process::ExitCode,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tokio::{sync::mpsc, time::MissedTickBehavior};
use tracing_subscriber::EnvFilter;

pub use api::MAX_AVATAR_BYTES;
pub use attenuation::{AttenuationController, AttenuationSettings, BusRamp};
pub use audio::{DeviceNotice, MicTestHandle};
pub use auth::{
    AccountSession, AuthError, AuthTiming, BodyFactory, BodyStream, LOGOUT_TIMEOUT,
    RefreshTokenSink, STREAM_IDLE_TIMEOUT, SessionNotice, UPLOAD_ANSWER_TIMEOUT, next_chunk,
    probe_server, recover_at, register_at,
};
pub use client::{
    ClientConfig, SessionLifecycle, SessionLifecycleSink, TestRoutes, run_client,
    run_client_with_lifecycle, run_client_with_video_device,
    run_client_with_video_device_and_program,
};
pub use directory::{Directory, DirectoryChanges, DirectorySink, RingsSink, VoiceTransition, VoiceTransitionSink};
pub use event_bus::{BusConfig, BusEvent, BusSnapshot, EventBus, EventBusSender};
pub use pylon_call_api::{
    CallEnd, CallPhase, CallQuality, ChangedBy, Cue, DeviceEntry, Listing, Notice, RemoteVideo,
    ShareOptions, ShareRequest, ShareSource, ShareState, SoundApp, TileKey, VideoSource,
    WatchState,
};
pub use pylon_media::{
    RecvCodec, SinkId,
    video::{
        decode::{DecodeAdapter, DecodeProbe, DecodedFrame, GpuDevice, SurfaceLayout},
        present::{FrameOutput, PresentationFeedback},
        watch::{VideoKind, WatchedRow},
    },
};
pub use pylon_voice_audio::{
    Device, DeviceLists, Devices as AudioBackend, EchoReference, HELD_FILL, InputMode,
    MAX_PROGRAM_SOURCES, MicLevel, NoiseSuppression, Profile, ProgramFeed, ProgramFigures,
    ProgramSignal, ProgramSources, ProgramTap, Settings as MicSettings, program,
};
pub use pylon_voice_e2ee::Status as E2eeStatus;
pub use pylon_voice_signal::{
    ChannelCodecs, NodeId, Snowflake, StreamKey,
    events::{ChannelType, ReadyRing, ReadyStream, VoiceStatePatch},
};
pub use rings::{IncomingRing, RingEndedInfo, RingNotification, RingTracker};
pub use session::CallSetup;
pub use settings::{
    AudioSettings, ChannelAudioOverride, NativeSettings, SETTINGS_VERSION, ServerAudioOverrides,
    SettingsError, VideoSettings,
};
pub use settings_store::{SettingsStore, WRITE_DEBOUNCE, WriteErrorSink};
pub use transports::{MAX_TRANSPORTS, TransportBudget, TransportBudgetError, TransportSlot};
pub use uplink::{SenderStats, SendingStats};
pub use view_roles::{LayerCapabilities, ViewRole};

/// How the call authenticates with the backend. Never logs secrets in `Debug`.
#[derive(Clone)]
pub enum AuthCredential {
    /// Interactive / CLI password login (`POST /auth/login`).
    Password(String),
    /// In-memory rotating refresh token handed from the supervisor (`POST /auth/refresh`).
    RefreshToken(String),
}

impl fmt::Debug for AuthCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthCredential::Password(_) => f.write_str("AuthCredential::Password([redacted])"),
            AuthCredential::RefreshToken(_) => {
                f.write_str("AuthCredential::RefreshToken([redacted])")
            }
        }
    }
}

/// What the host shows decoded video from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoDevice {
    /// A device on this adapter: it is the one asked what it decodes.
    Adapter(DecodeAdapter),
    /// A device without a GPU, or with one that decodes nothing: video is decoded in software and
    /// no GPU is asked.
    SoftwareOnly,
}

pub type FeedbackCallback = Box<dyn FnOnce(Arc<dyn PresentationFeedback>) + Send>;

pub struct CustomVideoOutput {
    pub output: Box<dyn FrameOutput<DecodedFrame>>,
    pub device: Option<GpuDevice>,
    pub layout: SurfaceLayout,
    pub on_feedback: Option<FeedbackCallback>,
}

/// Gives the output received video goes to: asked each time a receiving session opens and at each
/// `CallCommand::RestartVideo`, so it gives the output that is in use at that moment.
pub type VideoOutputBuilder =
    Box<dyn FnMut(&DecodeProbe, &DecodeAdapter) -> Result<CustomVideoOutput, String> + Send>;

#[derive(Debug, Clone)]
pub struct MemberSummary {
    pub client_id: String,
    pub display_name: String,
    pub muted: bool,
    pub deafened: bool,
    pub server_muted: bool,
    pub server_deafened: bool,
    pub speaking: bool,
}

#[derive(Debug, Clone)]
pub enum CallCommand {
    SetMuted(bool),
    SetDeafened(bool),
    SetInputMode(InputMode),
    SetPttActive(bool),
    SetInputDevice(Device),
    SetOutputDevice(Device),
    SetEchoReference(EchoReference),
    SetMicSettings(MicSettings),
    SetMonitor(bool),
    /// Whether to hand on the engines' reports for the debug views.
    SetDebugStats(bool),
    SetMasterVolume(f32),
    SetPeerAudio {
        client_id: Snowflake,
        gain: f32,
        muted: bool,
    },
    SetStreamAudio {
        client_id: Snowflake,
        gain: f32,
        muted: bool,
    },
    SetStreamAttenuation(AttenuationSettings),
    SwitchChannel(Snowflake),
    /// The same for a channel's id or name as a person types it.
    SwitchChannelNamed(String),
    WatchStream(StreamKey),
    StopWatchingStream(StreamKey),
    /// Starts or stops watching a tile (remote screen share or camera, or own preview).
    Watch {
        tile: TileKey,
        on: bool,
    },
    SetVideoViewRoles(HashMap<SinkId, ViewRole>),
    /// Whole tile view-role assignment keyed by `TileKey`; tiles not named default to `Hidden`.
    SetTileViewRoles(Vec<(TileKey, ViewRole)>),
    /// The output received video goes to was lost or replaced: everything made on it goes
    /// (`CallEvent::VideoSinkRemoved` for each sink), the `VideoOutputBuilder` is asked for an
    /// output again, and what was watched is watched on that one, each sink under a new id with the
    /// view role it had (`CallEvent::VideoSinkAdded`). When the builder has none to give,
    /// `CallEvent::VideoRecoveryNeeded` says why and video stays off until the next of these.
    /// Sound is not touched.
    RestartVideo,
    RingParticipants {
        channel_id: Snowflake,
        recipient_ids: Option<Vec<Snowflake>>,
    },
    DeclineCall {
        channel_id: Snowflake,
    },
    NetworkOffline,
    NetworkOnline,
    SystemWake,
    /// While a share is live this changes what is shared.
    StartShare(ShareRequest),
    RetuneShare(ShareOptions),
    PauseShare(bool),
    StopShare,
    StartCamera,
    PauseCamera(bool),
    StopCamera,
    /// The whole video section of the settings; what differs is applied.
    SetVideo(VideoSettings),
    /// Our own share or camera shown back to us, or no longer.
    SetPreview {
        source: VideoSource,
        on: bool,
    },
    /// True: list what can be shared and keep the list fresh until false.
    ListShareSources(bool),
    /// The same for the programs whose sound a share can carry.
    ListSoundApps(bool),
    ListCameras(bool),
    /// Plays a sound cue on the active call audio output at `gain` (0.0..=1.0).
    PlayCue {
        cue: Cue,
        gain: f32,
    },
    Leave,
}

#[derive(Debug, Clone)]
pub enum CallEvent {
    Joined {
        channel_id: String,
        channel_name: String,
        me: String,
    },
    ChannelSwitched {
        channel_id: String,
        channel_name: String,
    },
    Members(Vec<MemberSummary>),
    MicLevel(MicLevel),
    LocalTalking(bool),
    DeviceList(DeviceLists),
    DeviceNotice(DeviceNotice),
    Speaking(Vec<String>),
    E2eeStatus(E2eeStatus),
    ChannelCodecs(ChannelCodecs),
    StreamDirectory(Vec<ReadyStream>),
    StreamViewers {
        stream_key: StreamKey,
        viewers: Vec<Snowflake>,
    },
    SourcePaused {
        node: NodeId,
        owner: Snowflake,
        paused: bool,
    },
    RingEvent(RingNotification),
    SendKeyFramesRequested,
    /// A video sink to show. Its id is never given to another sink while the process lives.
    VideoSinkAdded {
        sink: SinkId,
        client: u64,
        member_name: String,
        kind: VideoKind,
        stream_key: Option<String>,
        codec: RecvCodec,
    },
    /// Said once for every sink that was added, before the sink that takes its place is.
    VideoSinkRemoved(SinkId),
    VideoStats(Vec<WatchedRow>),
    AudioState {
        muted: bool,
        deafened: bool,
        server_muted: bool,
        server_deafened: bool,
    },
    EventsState {
        connected: bool,
        resumed: Option<bool>,
    },
    SessionExpired(String),
    UpdateRequired(String),
    VideoRecoveryNeeded(String),
    /// The call's thread is alive: said once as the join begins and then about once a second until
    /// it returns, whatever the call is doing (signing in, joining, connected, reconnecting) and
    /// with no media at all. It stops only while something holds the thread itself.
    SessionHeartbeat,
    /// Our own share.
    Share(ShareState),
    /// Our own camera.
    Camera(ShareState),
    Sending(SendingStats),
    ShareSources(Listing<ShareSource>),
    SoundApps(Listing<SoundApp>),
    Cameras(Listing<DeviceEntry>),
    /// Something to say once.
    Notice(Notice),
}

pub type CallEventSink = Arc<dyn Fn(CallEvent) + Send + Sync>;

#[derive(Default)]
pub struct CallHooks {
    pub video_output: Option<VideoOutputBuilder>,
    /// What `video_output` shows video from. What the call tells the server it can watch is what
    /// this decodes. Without it the adapter the arguments name is asked, else the system's.
    pub video_device: Option<VideoDevice>,
    /// Acted on in the order sent. One that comes before the session can act on it is kept until
    /// it can; `Leave` is acted on at once whatever the join waits for.
    pub commands: Option<tokio::sync::mpsc::UnboundedReceiver<CallCommand>>,
    /// The join is a muted one: the server is told so from the first, and no sound of the
    /// microphone leaves before `CallCommand::SetMuted(false)`.
    pub start_muted: bool,
    /// The same for deafened, which silences the microphone too.
    pub start_deafened: bool,
    pub events: Option<CallEventSink>,
    /// Invoked whenever a refresh token is obtained on login or rotated via `/auth/refresh`.
    pub on_refresh_token: Option<RefreshTokenSink>,
    /// Optional path to `<data_dir>/settings.json` for loading & atomically persisting audio and
    /// per-server volume overrides.
    pub settings_path: Option<PathBuf>,
    pub quiet_stdout: bool,
}

static QUIET_STDOUT: AtomicBool = AtomicBool::new(false);

pub(crate) struct QuietGuard(bool);

impl QuietGuard {
    pub(crate) fn set(quiet: bool) -> Self {
        Self(QUIET_STDOUT.swap(quiet, Ordering::AcqRel))
    }
}

impl Drop for QuietGuard {
    fn drop(&mut self) {
        QUIET_STDOUT.store(self.0, Ordering::Release);
    }
}

/// The process's start: the clock the presenter's `timestamp_us` and the counting output's
/// microseconds count from.
pub fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// One JSON line on stdout, stamped with the wall clock in milliseconds since the Unix epoch
/// (`t_ms`) so lines from two programs can be laid side by side. Suppressed when `quiet_stdout`
/// is enabled by a GUI host.
pub(crate) fn emit(mut line: Value) {
    if QUIET_STDOUT.load(Ordering::Acquire) {
        return;
    }
    if let Value::Object(fields) = &mut line {
        let t_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        fields.insert("t_ms".into(), t_ms.into());
    }
    println!("{line}");
}

/// Joins a voice channel using the default CLI counting video output and stdout JSON reporting.
pub async fn join(args: args::Join, password: String) -> Result<(), String> {
    join_with_hooks(args, password, CallHooks::default()).await
}

/// Joins a voice channel with optional native video output, event sink, and control commands.
pub async fn join_with_hooks(
    args: args::Join,
    password: String,
    hooks: CallHooks,
) -> Result<(), String> {
    join_with_credential(args, AuthCredential::Password(password), hooks).await
}

/// Joins a voice channel using either password login or an in-memory rotating refresh token.
pub async fn join_with_credential(
    args: args::Join,
    credential: AuthCredential,
    hooks: CallHooks,
) -> Result<(), String> {
    let events = hooks.events.clone();
    let call = Box::pin(session::join_with_credential(args, credential, hooks));
    with_session_heartbeat(events, call).await
}

/// How often `CallEvent::SessionHeartbeat` is said.
const SESSION_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

/// Runs `call` with its heartbeat. Both are polled by the one task, so a wait inside the call (a
/// dial, a ticket, a backoff) never holds the heartbeat up, and a call that blocks its thread
/// stops it: a heartbeat in a task of its own would go on beating on another worker thread.
async fn with_session_heartbeat<T>(
    events: Option<CallEventSink>,
    call: impl Future<Output = T>,
) -> T {
    let Some(events) = events else {
        return call.await;
    };
    let mut call = pin!(call);
    let mut beat = tokio::time::interval(SESSION_HEARTBEAT_INTERVAL);
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = beat.tick() => events(CallEvent::SessionHeartbeat),
            ended = &mut call => return ended,
        }
    }
}

/// Says to the call what `sends` is told while it runs: the words of `--at`, counted from
/// `joined`, and with `--control` those that come on stdin. Goes on until it is dropped.
async fn say_words(
    mut sends: args::Sends,
    commands: mpsc::UnboundedSender<CallCommand>,
    mut joined: mpsc::UnboundedReceiver<()>,
) -> std::convert::Infallible {
    let (lines_tx, mut lines) = mpsc::unbounded_channel();
    if sends.control {
        let lines = lines_tx.clone();
        // A thread nobody waits for: a read of stdin ends only with a line or the process.
        let reading = std::thread::Builder::new().name("pylon-voice control".into());
        let reading = reading.spawn(move || {
            for line in std::io::stdin().lines() {
                let Ok(line) = line else { return };
                if !line.trim().is_empty() && lines.send(line).is_err() {
                    return;
                }
            }
        });
        if let Err(error) = reading {
            tracing::error!("no thread to read the control's words on: {error}");
        }
    }
    let mut at = std::mem::take(&mut sends.at);
    at.sort_by_key(|(after, _)| *after);
    let on_time = async {
        joined.recv().await;
        let start = tokio::time::Instant::now();
        for (after, line) in at {
            tokio::time::sleep_until(start + after).await;
            let _ = lines_tx.send(line);
        }
        std::future::pending::<()>().await;
    };
    let mut on_time = pin!(on_time);
    loop {
        let line = tokio::select! {
            Some(line) = lines.recv() => line,
            () = &mut on_time => continue,
        };
        let told = sends.words(&line);
        emit(json!({ "event": "control", "word": line, "error": told.as_ref().err() }));
        match told {
            Ok(told) => {
                for command in told {
                    let _ = commands.send(command);
                }
            }
            Err(error) => tracing::warn!("control: {error}"),
        }
    }
}

/// The call of the headless program, told what its arguments ask for beside the microphone.
async fn join_as_told(
    join_args: args::Join,
    password: String,
    interrupt: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<(), String> {
    let sends = join_args.sends.clone();
    let first = sends.first();
    if first.is_empty() && !sends.control && sends.at.is_empty() {
        let events = None;
        let call = Box::pin(session::join_with_credential_and_interrupt(
            join_args,
            AuthCredential::Password(password),
            CallHooks::default(),
            interrupt,
        ));
        return with_session_heartbeat(events, call).await;
    }
    let (commands, received) = mpsc::unbounded_channel();
    for command in first {
        let _ = commands.send(command);
    }
    let (joins, joined) = mpsc::unbounded_channel();
    let events: CallEventSink = Arc::new(move |event| {
        if matches!(event, CallEvent::Joined { .. }) {
            let _ = joins.send(());
        }
    });
    let hooks = CallHooks {
        commands: Some(received),
        events: Some(events.clone()),
        ..CallHooks::default()
    };
    let call = with_session_heartbeat(
        Some(events),
        Box::pin(session::join_with_credential_and_interrupt(
            join_args,
            AuthCredential::Password(password),
            hooks,
            interrupt,
        )),
    );
    tokio::select! {
        ended = call => ended,
        never = Box::pin(say_words(sends, commands, joined)) => match never {},
    }
}

/// The stack a call runs on. On Windows a program's main thread has only 1 MB, so call hosts run
/// the session on a thread with generous room.
pub const CALL_STACK: usize = 8 << 20;

/// Runs `work` on a thread with `CALL_STACK` of stack and waits for it.
fn with_room<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> std::io::Result<T> {
    let call = std::thread::Builder::new()
        .name("pylon-call".into())
        .stack_size(CALL_STACK)
        .spawn(work)?;
    Ok(call
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
}

/// Entry point for the headless `pylon-voice-cli` binary.
pub fn cli_main() -> ExitCode {
    epoch();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(
            EnvFilter::try_from_env("PYLON_VOICE_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    pylon_media::memory::return_large_blocks_to_the_system();

    let mut join_args = match args::parse(std::env::args().skip(1)) {
        Ok(args::Command::Join(join)) => join,
        Ok(args::Command::Devices(devices)) => return audio::devices(devices),
        Ok(args::Command::Help) => {
            eprintln!("{}", args::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}\n\n{}", args::USAGE);
            return ExitCode::from(2);
        }
    };
    join_args.sends.test_sources = true;
    // A share is captured in this process: before any window or monitor is looked at.
    #[cfg(target_os = "windows")]
    {
        use pylon_media::video::capture;
        capture::make_dpi_aware();
        capture::init_runtime();
    }
    let password = match std::env::var(args::PASSWORD_VAR) {
        Ok(password) if !password.is_empty() => password,
        _ => {
            eprintln!("set {} to the account's password", args::PASSWORD_VAR);
            return ExitCode::from(2);
        }
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!("tokio runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match with_room(move || {
        runtime.block_on(async move {
            // Only the CLI binary installs the process-wide Ctrl-C handler.
            let interrupt = session::watch_interrupts();
            join_as_told(join_args, password, Some(interrupt)).await
        })
    }) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(error)) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
        Err(error) => {
            tracing::error!("no thread for the call: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Counts the heartbeats among what the call core says.
    fn counted() -> (CallEventSink, Arc<Mutex<Vec<Instant>>>) {
        let beats = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&beats);
        let events: CallEventSink = Arc::new(move |event| {
            if matches!(event, CallEvent::SessionHeartbeat) {
                sink.lock().unwrap().push(Instant::now());
            }
        });
        (events, beats)
    }

    /// Uses `blocks` times 64 KB of the stack it is called on.
    #[inline(never)]
    fn deep(blocks: usize) -> usize {
        let mut block = [1_u8; 64 << 10];
        let block = std::hint::black_box(&mut block);
        if blocks == 0 {
            return 0;
        }
        deep(blocks - 1) + usize::from(block[blocks])
    }

    #[test]
    fn what_runs_with_room_may_use_three_megabytes_of_stack() {
        // This test's own thread has two.
        assert_eq!(with_room(|| deep(48)).unwrap(), 48);
    }

    #[tokio::test]
    async fn the_session_heartbeat_comes_every_second_while_the_login_waits_for_an_answer() {
        // Accepts and never answers: the login waits in one await, with no call and no media.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = silent.local_addr().unwrap().to_string();
        let words = ["join", "--host", &host, "--user", "u", "--channel", "c"];
        let Ok(args::Command::Join(join)) = args::parse(words.map(String::from)) else {
            panic!("the join's arguments did not parse");
        };
        let (events, beats) = counted();
        let hooks = CallHooks {
            events: Some(events),
            quiet_stdout: true,
            ..CallHooks::default()
        };
        let joining = join_with_credential(join, AuthCredential::Password("p".into()), hooks);
        let ended = tokio::time::timeout(Duration::from_millis(3_500), joining).await;
        assert!(ended.is_err(), "the login was answered: {ended:?}");
        let beats = beats.lock().unwrap().len();
        assert!((3..=5).contains(&beats), "{beats} heartbeats in 3.5 s");
    }

    #[tokio::test]
    async fn the_session_heartbeat_stops_while_the_call_blocks_its_thread_and_after_it_returns() {
        let (events, beats) = counted();
        let blocked = with_session_heartbeat(Some(events), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let from = Instant::now();
            std::thread::sleep(Duration::from_millis(2_500));
            (from, Instant::now())
        });
        let (from, to) = blocked.await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        let beats = beats.lock().unwrap();
        assert_eq!(
            beats.len(),
            1,
            "one as the call began and none after: {beats:?}"
        );
        assert!(beats[0] < from && from < to);
    }
}
