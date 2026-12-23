// Persistent client loop that outlives individual calls.
//
// Owns the account lifecycle (`SignedOut` ↔ `SigningIn` → `Online` ↔ `InCall` → `Online`),
// retains user intent (`muted`, `deafened`, `watched`, `view_roles`, settings, and cached decode
// probe per video layer) across calls, translates inner `CallEvent`s into whole-slice
// `ClientEvent`s, drives outside-call source/app/camera pickers, spawns REST work (`FetchAvatar`,
// `server_info`, `CallUser`, `Ring`, `DeclineRing`) off the call loop, and emits an uninterrupted
// 1 s `ClientEvent::Heartbeat` on the single task that runs the loop.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::SocketAddr,
    path::PathBuf,
    pin::pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant as StdInstant, SystemTime, UNIX_EPOCH},
};

use pylon_call_api::{
    AccountState, AudioSettings, CallEnd, CallPhase, CallQuality, CallState, ChangedBy, ChannelId,
    ClientCommand, ClientEvent, ClientId, DeviceEntry, DeviceState, DeviceTrouble, Directory,
    Encryption, EventLink, EventSink, Listing, MicLevel, NativeSettings, Notice, RemoteVideo,
    ResumeCall, Rings, ShareState, SignInError, SinkId, TileKey, TileStats, VideoSource, ViewRole,
};
use pylon_media::video::{
    decode::{DecodeAdapter, DecodeProbe, probe_software},
    watch::VideoKind,
};
use pylon_voice_audio::{
    Device, DeviceLists, DeviceState as AudioDeviceState, Devices as AudioBackend, ReopenState,
    StreamEvent, Way,
};
use pylon_voice_signal::{CloseCode, Snowflake, events::Channel};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, sleep_until, timeout_at},
};
use tracing::{debug, warn};

use crate::{
    CallCommand, CallEvent, CallEventSink, VideoDevice, VideoOutputBuilder,
    args::WatchVideo,
    audio::DeviceNotice,
    auth::{AccountSession, AuthError, AuthTiming, RefreshTokenSink, SessionNotice},
    cues::CueClips,
    directory::Directory as CoreDirectory,
    event_bus::{BusConfig, BusEvent, EventBus},
    idle_audio::{IdleAudio, IdleEvent},
    media::SharedVideoOutputBuilder,
    net,
    net_watch::{NetChange, NetWatch, target_host_port},
    pickers::{Found, List, LookId, Pickers, live::LiveLooks},
    rings::{RING_TICK_INTERVAL_MS, RingNotification},
    session::{
        self, BusTerminal, CallCancel, CallSetup, Commands, Link, Machine, SessionEvent,
        SessionEventSink, SessionOrder, probe_gpu_for_client, sides_for_client,
    },
    settings::{CaptureSettings, capture_echo_reference, capture_input_mode},
    settings_store::{SettingsStore, WriteErrorSink},
};

/// Interval between `ClientEvent::Heartbeat` emissions across all client states.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

/// Upper bound for `Shutdown` teardown so `ClientEvent::Ended` is always emitted well within the
/// host's 9 s quit deadline.
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(8);

/// Grace period for closing the event WebSocket on `SignOut` or `Shutdown`.
const BUS_CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Diagnostic network and test-routing overrides passed via `ClientConfig`.
#[derive(Debug, Clone, Default)]
pub struct TestRoutes {
    pub voice_via: Option<String>,
    pub media_via: Option<SocketAddr>,
    /// Optional HTTP API base URL override (e.g. `http://127.0.0.1:<port>` for local tests).
    pub api_base: Option<String>,
    /// Optional event WebSocket URL override (e.g. `ws://127.0.0.1:<port>/ws?v=1` for local tests).
    pub ws_url: Option<String>,
    /// Accepts test capture patterns and the drawn camera in share/camera commands.
    pub test_sources: bool,
}

/// Configuration for `run_client`.
pub struct ClientConfig {
    pub settings_path: PathBuf,
    pub device_name: String,
    /// `None` runs in safe mode without video decode or presentation.
    pub video_output: Option<VideoOutputBuilder>,
    /// Notified whenever a refresh token is obtained on sign-in or rotated mid-session.
    pub on_refresh_token: Option<RefreshTokenSink>,
    pub audio_backend: AudioBackend,
    pub via: TestRoutes,
}

/// Runs the persistent client loop until `ClientCommand::Shutdown` (or the command channel closes)
/// and emits `ClientEvent::Ended` before returning.
///
/// One task drives both the loop and the 1 s `ClientEvent::Heartbeat`: awaited I/O never pauses
/// the heartbeat, whereas blocking the executor thread would.
pub async fn run_client(
    config: ClientConfig,
    commands: UnboundedReceiver<ClientCommand>,
    events: EventSink,
) {
    let driver = pin!(run_client_driver(config, commands, Arc::clone(&events)));
    let mut beat = tokio::time::interval(HEARTBEAT_INTERVAL);
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut driver = driver;
    loop {
        tokio::select! {
            biased;
            _ = beat.tick() => events(ClientEvent::Heartbeat),
            () = &mut driver => return,
        }
    }
}

/// Active authenticated account session that outlives individual calls.
struct OnlineSession {
    epoch: u64,
    server: String,
    me: ClientId,
    account: AccountSession,
    link: Link,
    link_state: EventLink,
    has_ready: bool,
}

/// In-flight sign-in or session-resume task.
struct AuthTask {
    epoch: u64,
    server: String,
    resume_call: Option<ResumeCall>,
    handle: JoinHandle<Result<AccountSession, AuthError>>,
}

/// Completion messages from spawned REST tasks (never run inline on the call or client loop).
enum BgResult {
    ServerInfo {
        epoch: u64,
        name: String,
    },
    Avatar {
        epoch: u64,
        client: ClientId,
        source: String,
        bytes: Option<Arc<[u8]>>,
    },
    DmCreated {
        epoch: u64,
        client: ClientId,
        result: Result<Channel, AuthError>,
    },
    RingDone {
        epoch: u64,
        channel: ChannelId,
        clients: Vec<ClientId>,
        result: Result<Vec<Snowflake>, AuthError>,
    },
    DeclineDone {
        epoch: u64,
        result: Result<(), AuthError>,
    },
}

/// Action to take after an in-call loop returns.
enum PostCall {
    Idle,
    JoinNext(ChannelId),
    SignOut,
    Shutdown(Instant),
    SignedOutError(SignInError),
}

enum ProbeOutcome {
    Ready(Option<DecodeProbe>),
    Cancelled,
    SignOut,
    Shutdown(Instant),
}

struct ClientState {
    tls: rustls::ClientConfig,
    device_name: String,
    video_output: Option<SharedVideoOutputBuilder>,
    on_refresh_token: Option<RefreshTokenSink>,
    audio_backend: AudioBackend,
    via: TestRoutes,
    events: EventSink,

    // Retained across calls and sessions.
    settings_store: SettingsStore,
    startup_notice: Option<Notice>,
    settings: NativeSettings,
    muted: bool,
    deafened: bool,
    watched: BTreeSet<TileKey>,
    view_roles: BTreeMap<TileKey, ViewRole>,
    level_meter: bool,
    mic_test: bool,
    share_sources_wanted: bool,
    sound_apps_wanted: bool,

    // Cached video decode probe for the active video layer (cleared on `RestartVideo`).
    probed_for_layer: bool,
    cached_decodes: Option<DecodeProbe>,

    // Out-of-call audio (device lists, cues, level meter, mic test) and pre-decoded cue clips.
    cue_clips: Option<CueClips>,
    idle_audio: Option<IdleAudio>,
    idle_audio_rx: Option<UnboundedReceiver<IdleEvent>>,

    // OS local-route watcher polling reachability toward the server every 2 s while online.
    net_watch: Option<NetWatch>,
    net_watch_rx: Option<UnboundedReceiver<NetChange>>,
    auto_net_watch: bool,

    // Out-of-call pickers for share sources, sound apps, and cameras.
    idle_pickers: Pickers,
    idle_looks: LiveLooks,
    idle_found: UnboundedReceiver<(LookId, Found)>,
    cameras_one_shot: bool,

    // Last emitted slices to avoid redundant updates and preserve cross-event fields.
    account_state: AccountState,
    call_state: CallState,
    devices: DeviceState,
    remote_videos: Vec<RemoteVideo>,
    sink_to_tile: HashMap<SinkId, TileKey>,
    share_state: ShareState,
    camera_state: ShareState,
    speaking: Vec<ClientId>,
    local_sound: bool,
    local_talking: bool,
    quality: Option<CallQuality>,
    encryption: Encryption,
    pending_server_name: Option<String>,

    // Background REST channel and session lifecycle notifications.
    bg_tx: UnboundedSender<BgResult>,
    bg_rx: UnboundedReceiver<BgResult>,
    session_notices_tx: UnboundedSender<(u64, SessionNotice)>,
    session_notices_rx: UnboundedReceiver<(u64, SessionNotice)>,
    link_state_tx: UnboundedSender<(u64, EventLink)>,
    link_state_rx: UnboundedReceiver<(u64, EventLink)>,
    session_gen: u64,
    auth_task: Option<AuthTask>,
    online: Option<OnlineSession>,
    pending_join: Option<ChannelId>,
}

impl ClientState {
    fn new(config: ClientConfig, events: EventSink) -> Self {
        let err_events = Arc::clone(&events);
        let on_write_error: WriteErrorSink = Arc::new(move |err| {
            err_events(ClientEvent::Notice(Notice::SettingsNotSaved(err)));
        });
        let (settings_store, startup_notice) =
            SettingsStore::open(Some(config.settings_path), Some(on_write_error));
        let settings = settings_store.snapshot();
        let (bg_tx, bg_rx) = unbounded_channel();
        let (session_notices_tx, session_notices_rx) = unbounded_channel();
        let (link_state_tx, link_state_rx) = unbounded_channel();
        let (idle_looks, idle_found) = LiveLooks::new();
        let video_output = config.video_output.map(|b| Arc::new(Mutex::new(b)));
        let cue_clips = match CueClips::load() {
            Ok(clips) => Some(clips),
            Err(err) => {
                warn!(%err, "failed to load embedded sound cues");
                None
            }
        };
        Self {
            tls: net::tls_config(),
            device_name: config.device_name,
            video_output,
            on_refresh_token: config.on_refresh_token,
            audio_backend: config.audio_backend,
            via: config.via,
            events,
            settings_store,
            startup_notice,
            settings,
            muted: false,
            deafened: false,
            watched: BTreeSet::new(),
            view_roles: BTreeMap::new(),
            level_meter: false,
            mic_test: false,
            share_sources_wanted: false,
            sound_apps_wanted: false,
            probed_for_layer: false,
            cached_decodes: None,
            cue_clips,
            idle_audio: None,
            idle_audio_rx: None,
            net_watch: None,
            net_watch_rx: None,
            auto_net_watch: true,
            idle_pickers: Pickers::default(),
            idle_looks,
            idle_found,
            cameras_one_shot: false,
            account_state: AccountState::SignedOut(None),
            call_state: CallState::default(),
            devices: DeviceState::default(),
            remote_videos: Vec::new(),
            sink_to_tile: HashMap::new(),
            share_state: ShareState::Off,
            camera_state: ShareState::Off,
            speaking: Vec::new(),
            local_sound: false,
            local_talking: false,
            quality: None,
            encryption: Encryption::default(),
            pending_server_name: None,
            bg_tx,
            bg_rx,
            session_notices_tx,
            session_notices_rx,
            link_state_tx,
            link_state_rx,
            session_gen: 0,
            auth_task: None,
            online: None,
            pending_join: None,
        }
    }

    fn emit(&self, event: ClientEvent) {
        (self.events)(event);
    }

    fn emit_account(&mut self, next: AccountState) {
        if self.account_state != next {
            self.account_state = next.clone();
            self.emit(ClientEvent::Account(next));
        }
    }

    fn emit_call(&mut self) {
        self.emit(ClientEvent::Call(self.call_state.clone()));
    }

    fn emit_settings(&self) {
        self.emit(ClientEvent::Settings(Arc::new(self.settings.clone())));
    }

    fn persist_settings(&self) {
        self.settings_store.set(self.settings.clone());
    }

    fn start_idle_audio(&mut self) {
        if self.idle_audio.is_some() {
            return;
        }
        let Some(clips) = self.cue_clips.clone() else {
            return;
        };
        match IdleAudio::start_on(self.audio_backend, &self.settings.audio, clips) {
            Ok((idle, rx)) => {
                if self.level_meter {
                    idle.set_level_meter(true);
                }
                if self.mic_test {
                    idle.set_mic_test(true);
                }
                self.idle_audio = Some(idle);
                self.idle_audio_rx = Some(rx);
            }
            Err(err) => {
                warn!(%err, "failed to start idle audio");
            }
        }
    }

    async fn stop_idle_audio(&mut self, deadline: Option<Instant>) {
        if let Some(idle) = self.idle_audio.take() {
            match deadline {
                Some(until) => {
                    let _ = timeout_at(until, idle.stop()).await;
                }
                None => {
                    idle.stop().await;
                }
            }
        }
        if let Some(mut rx) = self.idle_audio_rx.take() {
            while let Ok(ev) = rx.try_recv() {
                self.on_idle_audio_event(ev);
            }
        }
    }

    fn on_idle_audio_event(&mut self, event: IdleEvent) {
        match event {
            IdleEvent::Devices(lists) => {
                let (inputs, outputs) = map_device_lists(lists);
                if self.devices.inputs != inputs || self.devices.outputs != outputs {
                    self.devices.inputs = inputs;
                    self.devices.outputs = outputs;
                    self.emit(ClientEvent::Devices(self.devices.clone()));
                }
            }
            IdleEvent::Level(level) => {
                if self.level_meter || self.mic_test {
                    self.emit(ClientEvent::MicLevel(MicLevel {
                        level: level.level,
                        gate_open: level.gate_open,
                        threshold: level.threshold,
                    }));
                }
            }
            IdleEvent::Notice(notice) => {
                if apply_device_notice(&mut self.devices, &self.settings.audio, notice) {
                    self.emit(ClientEvent::Devices(self.devices.clone()));
                }
            }
        }
    }

    fn start_net_watch(&mut self, server: &str) {
        if !self.auto_net_watch {
            return;
        }
        self.stop_net_watch();
        let Some((host, port)) = target_host_port(
            server,
            self.via.ws_url.as_deref(),
            self.via.api_base.as_deref(),
        ) else {
            return;
        };
        match NetWatch::start(host, port) {
            Ok((watch, rx)) => {
                self.net_watch = Some(watch);
                self.net_watch_rx = Some(rx);
            }
            Err(err) => warn!(%err, "failed to start network route watcher"),
        }
    }

    fn stop_net_watch(&mut self) {
        self.net_watch = None;
        if self.auto_net_watch {
            self.net_watch_rx = None;
        }
    }

    fn normalized_decode_adapter(&self) -> Option<String> {
        self.settings
            .video
            .decode_adapter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    fn video_device(&self) -> Option<VideoDevice> {
        if self.settings.video.software_only {
            Some(VideoDevice::SoftwareOnly)
        } else {
            self.normalized_decode_adapter()
                .map(|adapter| VideoDevice::Adapter(DecodeAdapter::Named(adapter)))
        }
    }

    /// Probes video decode capabilities once per video layer off the executor thread.
    async fn ensure_decode_probe(
        &mut self,
        commands: &mut UnboundedReceiver<ClientCommand>,
    ) -> ProbeOutcome {
        if self.video_output.is_none() {
            return ProbeOutcome::Ready(None);
        }
        if self.probed_for_layer {
            return ProbeOutcome::Ready(self.cached_decodes.clone());
        }
        if self.settings.video.software_only {
            let probe = Some(probe_software());
            self.cached_decodes = probe.clone();
            self.probed_for_layer = true;
            return ProbeOutcome::Ready(probe);
        }
        let adapter = match self.video_device() {
            Some(VideoDevice::Adapter(adapter)) => adapter,
            _ => DecodeAdapter::System,
        };
        let mut handle = tokio::task::spawn_blocking(move || probe_gpu_for_client(&adapter));
        loop {
            tokio::select! {
                biased;
                res = &mut handle => {
                    let probe = res.ok().flatten();
                    self.cached_decodes = probe.clone();
                    self.probed_for_layer = true;
                    return ProbeOutcome::Ready(probe);
                }
                cmd = commands.recv() => {
                    match cmd {
                        None | Some(ClientCommand::Shutdown) => {
                            return ProbeOutcome::Shutdown(Instant::now() + SHUTDOWN_BUDGET);
                        }
                        Some(ClientCommand::SignOut) => {
                            return ProbeOutcome::SignOut;
                        }
                        Some(ClientCommand::Leave) => {
                            self.pending_join = None;
                            return ProbeOutcome::Cancelled;
                        }
                        Some(ClientCommand::SetMuted(m)) => {
                            self.muted = m;
                            self.call_state.muted = m;
                            self.emit_call();
                        }
                        Some(ClientCommand::SetDeafened(d)) => {
                            self.deafened = d;
                            self.call_state.deafened = d;
                            self.emit_call();
                        }
                        Some(ClientCommand::FetchAvatar { client, source }) => {
                            self.spawn_fetch_avatar(client, source);
                        }
                        Some(other) => {
                            self.handle_non_call_command(other);
                        }
                    }
                }
                Some(bg) = self.bg_rx.recv() => {
                    self.handle_bg_result(bg, None, None);
                }
                idle_ev = recv_opt(&mut self.idle_audio_rx) => {
                    if let Some(ev) = idle_ev {
                        self.on_idle_audio_event(ev);
                    }
                }
            }
        }
    }

    fn start_sign_in(&mut self, server: String, user: String, password: String) {
        let server = server.trim().to_string();
        if server.is_empty() {
            self.emit_account(AccountState::SignedOut(Some(SignInError::BadServer(
                "server address is empty".into(),
            ))));
            return;
        }
        self.cancel_auth_task();
        self.session_gen += 1;
        let epoch = self.session_gen;
        self.emit_account(AccountState::SigningIn);

        let tls = self.tls.clone();
        let device_name = self.device_name.clone();
        let api_base = self.via.api_base.clone();
        let server_req = server.clone();
        let handle = tokio::spawn(async move {
            match api_base {
                Some(base) => {
                    AccountSession::login_at_base(
                        &tls,
                        base,
                        &user,
                        &password,
                        &device_name,
                        AuthTiming::default(),
                    )
                    .await
                }
                None => {
                    AccountSession::login(&tls, &server_req, &user, &password, &device_name).await
                }
            }
        });
        self.auth_task = Some(AuthTask {
            epoch,
            server,
            resume_call: None,
            handle,
        });
    }

    fn start_resume_session(
        &mut self,
        server: String,
        refresh_token: String,
        call: Option<ResumeCall>,
    ) {
        let server = server.trim().to_string();
        if server.is_empty() {
            self.emit_account(AccountState::SignedOut(Some(SignInError::BadServer(
                "server address is empty".into(),
            ))));
            return;
        }
        if let Some(resume) = &call {
            self.muted = resume.muted;
            self.deafened = resume.deafened;
            self.call_state.muted = resume.muted;
            self.call_state.deafened = resume.deafened;
            self.watched = resume.watched.iter().cloned().collect();
            self.emit_call();
        }
        self.cancel_auth_task();
        self.session_gen += 1;
        let epoch = self.session_gen;
        self.emit_account(AccountState::SigningIn);

        let tls = self.tls.clone();
        let api_base = self.via.api_base.clone();
        let server_req = server.clone();
        let handle = tokio::spawn(async move {
            match api_base {
                Some(base) => {
                    AccountSession::from_refresh_token_at_base(
                        &tls,
                        base,
                        refresh_token,
                        AuthTiming::default(),
                    )
                    .await
                }
                None => AccountSession::from_refresh_token(&tls, &server_req, refresh_token).await,
            }
        });
        self.auth_task = Some(AuthTask {
            epoch,
            server,
            resume_call: call,
            handle,
        });
    }

    fn cancel_auth_task(&mut self) {
        if let Some(task) = self.auth_task.take() {
            task.handle.abort();
        }
    }

    fn finish_auth(
        &mut self,
        epoch: u64,
        server: String,
        resume_call: Option<ResumeCall>,
        result: Result<AccountSession, AuthError>,
    ) {
        if epoch != self.session_gen {
            return;
        }
        let account = match result {
            Ok(account) => account,
            Err(err) => {
                self.emit_account(AccountState::SignedOut(Some(map_auth_error(err))));
                return;
            }
        };
        if let Some(sink) = self.on_refresh_token.clone() {
            account.set_refresh_token_sink(sink);
        }
        let Some(client) = account.client() else {
            self.emit_account(AccountState::SignedOut(Some(SignInError::BadServer(
                "authentication answer carried no client record".into(),
            ))));
            return;
        };
        let me = client.id;
        let notice_tx = self.session_notices_tx.clone();
        account.set_notice_sink(Arc::new(move |notice| {
            let _ = notice_tx.send((epoch, notice));
        }));
        let proactive_refresh = Some(account.start_proactive_refresh());
        let mut bus_config = BusConfig::for_host(&server);
        if let Some(ws_url) = &self.via.ws_url {
            bus_config.ws_url = ws_url.clone();
        }
        let bus = EventBus::start(self.tls.clone(), account.clone(), bus_config);
        let mut link = Link::new(
            bus,
            proactive_refresh,
            CoreDirectory::new(&server),
            Commands::default(),
        );
        let events_dir = Arc::clone(&self.events);
        link.set_directory_sink(Some(Arc::new(move |dir| {
            events_dir(ClientEvent::Directory(dir));
        })));
        let events_rings = Arc::clone(&self.events);
        link.set_rings_sink(Some(Arc::new(move |rings| {
            events_rings(ClientEvent::Rings(rings));
        })));
        let link_state_tx = self.link_state_tx.clone();
        link.set_link_state_sink(Some(Arc::new(move |state| {
            let _ = link_state_tx.send((epoch, state));
        })));

        // Fetch the server display name off the loop without stalling sign-in or heartbeats.
        let bg_tx = self.bg_tx.clone();
        let account_info = account.clone();
        tokio::spawn(async move {
            if let Ok(info) = account_info.server_info().await
                && !info.name.trim().is_empty()
            {
                let _ = bg_tx.send(BgResult::ServerInfo {
                    epoch,
                    name: info.name,
                });
            }
        });

        self.pending_join = resume_call.map(|c| c.channel);
        self.start_net_watch(&server);
        self.online = Some(OnlineSession {
            epoch,
            server,
            me,
            account,
            link,
            link_state: EventLink::Reconnecting { attempt: 0 },
            has_ready: false,
        });
    }

    async fn sign_out(&mut self, error: Option<SignInError>, call_logout: bool) {
        self.cancel_auth_task();
        self.stop_net_watch();
        self.pending_join = None;
        self.pending_server_name = None;
        self.session_gen += 1;

        if let Some(mut online) = self.online.take() {
            drop(online.link.proactive_refresh.take());
            online.link.events.close(BUS_CLOSE_WAIT).await;
            if call_logout {
                online.account.logout().await;
            } else {
                online.account.clear();
            }
        }

        self.reset_session_slices();
        self.emit_account(AccountState::SignedOut(error));
    }

    async fn shutdown_all(&mut self, deadline: Instant) {
        self.cancel_auth_task();
        self.stop_net_watch();
        self.pending_join = None;
        self.stop_idle_audio(Some(deadline)).await;
        self.idle_pickers
            .stop(StdInstant::now(), &mut self.idle_looks);
        if let Some(mut online) = self.online.take() {
            drop(online.link.proactive_refresh.take());
            let close_wait = deadline
                .saturating_duration_since(Instant::now())
                .min(BUS_CLOSE_WAIT);
            let _ = timeout_at(deadline, online.link.events.close(close_wait)).await;
        }
        let store = self.settings_store.clone();
        let flush = tokio::task::spawn_blocking(move || store.flush());
        let _ = timeout_at(deadline, flush).await;
        self.emit(ClientEvent::Ended);
    }

    fn reset_session_slices(&mut self) {
        self.reset_call_slices(None);
        self.emit(ClientEvent::Directory(Arc::new(Directory::default())));
        self.emit(ClientEvent::Rings(Rings::default()));
    }

    fn reset_call_slices(&mut self, ended: Option<(ChannelId, CallEnd)>) {
        self.call_state = CallState {
            phase: CallPhase::None,
            muted: self.muted,
            deafened: self.deafened,
            gagged: false,
            server_deafened: false,
            ended,
        };
        self.emit_call();
        if !self.remote_videos.is_empty() {
            self.remote_videos.clear();
            self.sink_to_tile.clear();
            self.emit(ClientEvent::Video(Vec::new()));
        }
        if !self.speaking.is_empty() {
            self.speaking.clear();
            self.emit(ClientEvent::Speaking(Vec::new()));
        }
        if self.local_sound {
            self.local_sound = false;
            self.emit(ClientEvent::LocalSound(false));
        }
        if self.local_talking {
            self.local_talking = false;
            self.emit(ClientEvent::LocalTalking(false));
        }
        if self.quality.is_some() {
            self.quality = None;
            self.emit(ClientEvent::Quality(None));
        }
        if self.encryption != Encryption::default() {
            self.encryption = Encryption::default();
            self.emit(ClientEvent::Encryption(Encryption::default()));
        }
        if self.share_state != ShareState::Off {
            self.share_state = ShareState::Off;
            self.emit(ClientEvent::Share(ShareState::Off));
        }
        if self.camera_state != ShareState::Off {
            self.camera_state = ShareState::Off;
            self.emit(ClientEvent::Camera(ShareState::Off));
        }
    }

    fn spawn_fetch_avatar_with(
        &self,
        account: AccountSession,
        epoch: u64,
        client: ClientId,
        source: String,
    ) {
        let bg_tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let bytes = match account.fetch_avatar(&source).await {
                Ok(data) if !data.is_empty() => Some(Arc::from(data.into_boxed_slice())),
                Ok(_) => None,
                Err(err) => {
                    debug!(%client, %err, "avatar fetch failed");
                    None
                }
            };
            let _ = bg_tx.send(BgResult::Avatar {
                epoch,
                client,
                source,
                bytes,
            });
        });
    }

    fn spawn_fetch_avatar(&self, client: ClientId, source: String) {
        let Some(online) = &self.online else {
            self.emit(ClientEvent::Avatar {
                client,
                source,
                bytes: None,
            });
            return;
        };
        self.spawn_fetch_avatar_with(online.account.clone(), online.epoch, client, source);
    }

    fn spawn_call_user_with(&self, account: AccountSession, epoch: u64, client: ClientId) {
        let bg_tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let result = account.create_dm(std::slice::from_ref(&client)).await;
            let _ = bg_tx.send(BgResult::DmCreated {
                epoch,
                client,
                result,
            });
        });
    }

    fn spawn_call_user(&self, client: ClientId) {
        let Some(online) = &self.online else {
            self.emit(ClientEvent::Notice(Notice::CallFailed {
                client,
                text: "Not signed in".into(),
            }));
            return;
        };
        self.spawn_call_user_with(online.account.clone(), online.epoch, client);
    }

    fn spawn_ring_with(
        &self,
        account: AccountSession,
        epoch: u64,
        channel: ChannelId,
        clients: Vec<ClientId>,
    ) {
        let bg_tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let recipients = (!clients.is_empty()).then_some(clients.as_slice());
            let result = account.ring_call(&channel, recipients).await;
            let _ = bg_tx.send(BgResult::RingDone {
                epoch,
                channel,
                clients,
                result,
            });
        });
    }

    fn spawn_ring(&self, channel: ChannelId, clients: Vec<ClientId>) {
        let Some(online) = &self.online else {
            return;
        };
        self.spawn_ring_with(online.account.clone(), online.epoch, channel, clients);
    }

    fn spawn_decline_ring_with(&self, account: AccountSession, epoch: u64, channel: ChannelId) {
        let bg_tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let result = account.decline_call(&channel).await;
            let _ = bg_tx.send(BgResult::DeclineDone { epoch, result });
        });
    }

    fn spawn_decline_ring(&mut self, channel: ChannelId) {
        let Some(online) = &mut self.online else {
            return;
        };
        let changes = online.link.directory.decline_ring(&channel);
        online.link.emit_directory_changes(changes);
        let account = online.account.clone();
        let epoch = online.epoch;
        self.spawn_decline_ring_with(account, epoch, channel);
    }

    /// Handles commands that update retained client state or idle pickers without touching a call.
    fn handle_non_call_command(&mut self, cmd: ClientCommand) {
        match cmd {
            ClientCommand::SetMuted(m) => {
                self.muted = m;
                self.call_state.muted = m;
                self.emit_call();
            }
            ClientCommand::SetDeafened(d) => {
                self.deafened = d;
                self.call_state.deafened = d;
                self.emit_call();
            }
            ClientCommand::SetPttActive(_) => {}
            ClientCommand::SetPeerAudio { client, level } => {
                if let Some(online) = &self.online {
                    self.settings.set_peer_audio(
                        &online.server,
                        client.as_str(),
                        level.gain,
                        level.muted,
                    );
                    self.persist_settings();
                    self.emit_settings();
                }
            }
            ClientCommand::SetStreamAudio { client, level } => {
                if let Some(online) = &self.online {
                    self.settings.set_stream_audio(
                        &online.server,
                        client.as_str(),
                        level.gain,
                        level.muted,
                    );
                    self.persist_settings();
                    self.emit_settings();
                }
            }
            ClientCommand::Watch { tile, on } => {
                if on {
                    self.watched.insert(tile);
                } else {
                    self.watched.remove(&tile);
                }
            }
            ClientCommand::SetViewRoles(roles) => {
                self.view_roles = roles.into_iter().collect();
            }
            ClientCommand::RestartVideo => {
                self.probed_for_layer = false;
                self.cached_decodes = None;
            }
            ClientCommand::SystemWake => {
                if let Some(online) = &self.online {
                    if let Some(guard) = &online.link.proactive_refresh {
                        guard.wake();
                    }
                    online.link.events.notify_wake();
                }
            }
            ClientCommand::FetchAvatar { client, source } => {
                self.spawn_fetch_avatar(client, source);
            }
            ClientCommand::SetAudio(mut audio) => {
                audio.clamp();
                let mut devices_changed = false;
                if audio.input_device == "default"
                    && matches!(
                        self.devices.input_trouble,
                        Some(DeviceTrouble::UsingDefault { .. })
                    )
                {
                    self.devices.input_trouble = None;
                    devices_changed = true;
                }
                if audio.output_device == "default"
                    && matches!(
                        self.devices.output_trouble,
                        Some(DeviceTrouble::UsingDefault { .. })
                    )
                {
                    self.devices.output_trouble = None;
                    devices_changed = true;
                }
                self.settings.audio = audio;
                if let Some(idle) = &self.idle_audio {
                    idle.set_audio(&self.settings.audio);
                }
                if devices_changed {
                    self.emit(ClientEvent::Devices(self.devices.clone()));
                }
                self.persist_settings();
                self.emit_settings();
            }
            ClientCommand::SetVideo(video) => {
                let decode_changed = video.software_only != self.settings.video.software_only
                    || video.decode_adapter != self.settings.video.decode_adapter;
                self.settings.video = video;
                if decode_changed {
                    self.probed_for_layer = false;
                    self.cached_decodes = None;
                }
                self.persist_settings();
                self.emit_settings();
                self.refresh_cameras_once();
            }
            ClientCommand::SetKeys(keys) => {
                self.settings.keys = keys;
                self.persist_settings();
                self.emit_settings();
            }
            ClientCommand::SetSounds(mut sounds) => {
                sounds.clamp();
                self.settings.sounds = sounds;
                self.persist_settings();
                self.emit_settings();
            }
            ClientCommand::SetInterface(mut iface) => {
                iface.clamp();
                self.settings.interface = iface;
                self.persist_settings();
                self.emit_settings();
            }
            ClientCommand::SetLevelMeter(on) => {
                self.level_meter = on;
                if let Some(idle) = &self.idle_audio {
                    idle.set_level_meter(on);
                }
            }
            ClientCommand::SetMicTest(on) => {
                self.mic_test = on;
                if let Some(idle) = &self.idle_audio {
                    idle.set_mic_test(on);
                }
            }
            ClientCommand::PlayCue(cue) => {
                if let Some(idle) = &self.idle_audio {
                    idle.play_cue(cue, self.settings.sounds.volume);
                }
            }
            ClientCommand::ListShareSources(on) => {
                self.share_sources_wanted = on;
                self.idle_pickers.ask(
                    List::ShareSources,
                    on,
                    StdInstant::now(),
                    &mut self.idle_looks,
                );
                self.drain_idle_picker_events();
            }
            ClientCommand::ListSoundApps(on) => {
                self.sound_apps_wanted = on;
                self.idle_pickers
                    .ask(List::SoundApps, on, StdInstant::now(), &mut self.idle_looks);
                self.drain_idle_picker_events();
            }
            ClientCommand::StopShare => {
                if self.share_state != ShareState::Off {
                    self.share_state = ShareState::Off;
                    self.emit(ClientEvent::Share(ShareState::Off));
                }
            }
            ClientCommand::StopCamera => {
                if self.camera_state != ShareState::Off {
                    self.camera_state = ShareState::Off;
                    self.emit(ClientEvent::Camera(ShareState::Off));
                }
            }
            ClientCommand::StartShare(_)
            | ClientCommand::RetuneShare(_)
            | ClientCommand::PauseShare(_)
            | ClientCommand::StartCamera
            | ClientCommand::PauseCamera(_)
            | ClientCommand::Leave => {}
            ClientCommand::CallUser(client) => self.spawn_call_user(client),
            ClientCommand::Ring { channel, clients } => self.spawn_ring(channel, clients),
            ClientCommand::DeclineRing(channel) => self.spawn_decline_ring(channel),
            ClientCommand::SignIn { .. }
            | ClientCommand::ResumeSession { .. }
            | ClientCommand::SignOut
            | ClientCommand::Shutdown
            | ClientCommand::Join(_) => {}
        }
    }

    fn refresh_cameras_once(&mut self) {
        if self.audio_backend == AudioBackend::Test || self.cameras_one_shot {
            return;
        }
        self.cameras_one_shot = true;
        self.idle_pickers
            .ask(List::Cameras, true, StdInstant::now(), &mut self.idle_looks);
        self.drain_idle_picker_events();
    }

    fn drain_idle_picker_events(&mut self) {
        let mut stop_cameras = false;
        for event in self.idle_pickers.take_events() {
            match event {
                CallEvent::ShareSources(listing) => self.emit(ClientEvent::ShareSources(listing)),
                CallEvent::SoundApps(listing) => self.emit(ClientEvent::SoundApps(listing)),
                CallEvent::Cameras(Listing::Ready(cams)) => {
                    stop_cameras = self.cameras_one_shot;
                    if self.devices.cameras != cams {
                        self.devices.cameras = cams;
                        self.emit(ClientEvent::Devices(self.devices.clone()));
                    }
                }
                CallEvent::Cameras(Listing::Failed(_)) => {
                    stop_cameras = self.cameras_one_shot;
                }
                _ => {}
            }
        }
        if stop_cameras {
            self.cameras_one_shot = false;
            self.idle_pickers.ask(
                List::Cameras,
                false,
                StdInstant::now(),
                &mut self.idle_looks,
            );
        }
    }

    fn handle_bg_result(
        &mut self,
        bg: BgResult,
        in_call_orders: Option<&UnboundedSender<SessionOrder>>,
        me_in_call: Option<&ClientId>,
    ) -> Option<ChannelId> {
        let in_call = in_call_orders.is_some();
        match bg {
            BgResult::ServerInfo { epoch, name } => {
                if epoch != self.session_gen {
                    return None;
                }
                if in_call {
                    self.pending_server_name = Some(name);
                } else if let Some(online) = &mut self.online
                    && online.link.directory.set_server_name(name)
                {
                    let dir = online.link.directory.build();
                    self.emit(ClientEvent::Directory(dir));
                }
                None
            }
            BgResult::Avatar {
                epoch,
                client,
                source,
                bytes,
            } => {
                if epoch == self.session_gen {
                    self.emit(ClientEvent::Avatar {
                        client,
                        source,
                        bytes,
                    });
                }
                None
            }
            BgResult::DmCreated {
                epoch,
                client,
                result,
            } => {
                if epoch != self.session_gen {
                    return None;
                }
                match result {
                    Ok(mut ch) => {
                        if ch.participant_ids.is_empty() {
                            if let Some(me) = me_in_call
                                .cloned()
                                .or_else(|| self.online.as_ref().map(|o| o.me.clone()))
                            {
                                ch.participant_ids.push(me);
                            }
                            if !ch.participant_ids.contains(&client) {
                                ch.participant_ids.push(client);
                            }
                        }
                        let ch_id = ch.id.clone();
                        if let Some(orders) = in_call_orders {
                            let _ = orders.send(SessionOrder::RegisterChannel(ch));
                        } else if let Some(online) = &mut self.online {
                            online
                                .link
                                .directory
                                .snapshot_mut()
                                .channels
                                .insert(ch.id.clone(), ch);
                            let dir = online.link.directory.build();
                            self.emit(ClientEvent::Directory(dir));
                        }
                        Some(ch_id)
                    }
                    Err(err) => {
                        self.emit(ClientEvent::Notice(Notice::CallFailed {
                            client,
                            text: err.to_string(),
                        }));
                        None
                    }
                }
            }
            BgResult::RingDone {
                epoch,
                channel,
                clients,
                result,
            } => {
                if epoch != self.session_gen {
                    return None;
                }
                match result {
                    Ok(rung) => {
                        if !rung.is_empty() {
                            if let Some(orders) = in_call_orders {
                                let _ = orders.send(SessionOrder::RecordOutgoingRing {
                                    channel_id: channel,
                                    recipients: rung.clone(),
                                });
                            } else if let Some(online) = &mut self.online {
                                let changes = online.link.directory.start_outgoing_ring(
                                    channel,
                                    &rung,
                                    unix_now_ms(),
                                );
                                online.link.emit_directory_changes(changes);
                            }
                        }
                        for client in clients {
                            if !rung.contains(&client) {
                                self.emit(ClientEvent::Notice(Notice::NotAvailable(client)));
                            }
                        }
                    }
                    Err(AuthError::Refused {
                        status: 429,
                        message,
                        ..
                    }) => {
                        self.emit(ClientEvent::Notice(Notice::RingLimited(message)));
                    }
                    Err(err) => {
                        for client in clients {
                            self.emit(ClientEvent::Notice(Notice::RingFailed {
                                client,
                                text: err.to_string(),
                            }));
                        }
                    }
                }
                None
            }
            BgResult::DeclineDone { epoch, result } => {
                if epoch == self.session_gen
                    && let Err(err) = result
                {
                    self.emit(ClientEvent::Notice(Notice::DeclineFailed(err.to_string())));
                }
                None
            }
        }
    }

    fn build_call_setup(
        &self,
        server: &str,
        decodes: Option<DecodeProbe>,
        ui_events: CallEventSink,
        session_events: SessionEventSink,
    ) -> CallSetup {
        let mut setup = CallSetup::from_settings(
            server.to_string(),
            self.settings.clone(),
            None,
            self.muted,
            self.deafened,
        );
        setup.settings_store = Some(self.settings_store.clone());
        setup.watched_tiles = self.watched.clone();
        setup.tile_view_roles = self
            .view_roles
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        setup.view_roles_explicit = !self.view_roles.is_empty();
        setup.voice_via = self.via.voice_via.clone();
        setup.media_via = self.via.media_via;
        setup.video_output = self.video_output.clone();
        setup.video_device = self.video_device();
        setup.decodes = decodes;
        setup.decodes_probed = self.probed_for_layer;
        setup.cue_clips = self.cue_clips.clone();
        setup.events = Some(ui_events);
        setup.session_events = Some(session_events);
        setup.test_sources = self.via.test_sources;
        let use_cpu_sides = self.audio_backend == AudioBackend::Test;
        setup.sides = sides_for_client(use_cpu_sides);
        setup.machine = Machine::for_backend(self.audio_backend);
        if self.video_output.is_some() {
            setup.watch = WatchVideo {
                receive: true,
                decode_adapter: if self.settings.video.software_only {
                    None
                } else {
                    self.normalized_decode_adapter()
                },
                ..WatchVideo::default()
            };
        }
        setup
    }

    fn on_session_event(
        &mut self,
        event: SessionEvent,
        active_channel: &mut ChannelId,
        switching_to: &mut Option<ChannelId>,
    ) {
        match event {
            SessionEvent::Phase(phase) => {
                if !matches!(self.call_state.phase, CallPhase::Leaving { .. })
                    && self.call_state.phase != phase
                {
                    self.call_state.phase = phase;
                    self.emit_call();
                }
            }
            SessionEvent::ChannelChanged { from, to, by } => {
                if let Some(ch) = &to {
                    *active_channel = ch.clone();
                    if switching_to.as_ref() == Some(ch) {
                        *switching_to = None;
                    }
                }
                self.emit(ClientEvent::ChannelChanged { from, to, by });
            }
            SessionEvent::Sources(videos) => {
                if self.remote_videos != videos {
                    self.remote_videos = videos.clone();
                    self.emit(ClientEvent::Video(videos));
                }
            }
            SessionEvent::LocalSound(sound) => {
                if self.local_sound != sound {
                    self.local_sound = sound;
                    self.emit(ClientEvent::LocalSound(sound));
                }
            }
            SessionEvent::Quality(quality) => {
                if quality.is_some() || self.quality.is_some() {
                    self.quality = quality;
                    self.emit(ClientEvent::Quality(quality));
                }
            }
        }
    }

    /// Translates an inner `CallEvent` into whole-slice `ClientEvent`s.
    fn on_call_event(
        &mut self,
        event: CallEvent,
        active_channel: &mut ChannelId,
        joined_once: &mut bool,
    ) {
        match event {
            CallEvent::Joined { channel_id, .. } => {
                if let Some(ch) = Snowflake::parse(&channel_id) {
                    *active_channel = ch.clone();
                    *joined_once = true;
                    self.call_state.phase = CallPhase::Connected {
                        channel: ch.clone(),
                    };
                    self.call_state.ended = None;
                    self.emit_call();
                    self.emit(ClientEvent::ChannelChanged {
                        from: None,
                        to: Some(ch),
                        by: ChangedBy::Us,
                    });
                }
            }
            CallEvent::ChannelSwitched { .. } => {
                // `SessionEvent::ChannelChanged` and `SessionEvent::Phase` carry authoritative
                // `ChangedBy` and `CallPhase` updates.
            }
            CallEvent::AudioState {
                muted,
                deafened,
                server_muted,
                server_deafened,
            } => {
                let changed = self.call_state.muted != muted
                    || self.call_state.deafened != deafened
                    || self.call_state.gagged != server_muted
                    || self.call_state.server_deafened != server_deafened;
                self.call_state.muted = muted;
                self.call_state.deafened = deafened;
                self.call_state.gagged = server_muted;
                self.call_state.server_deafened = server_deafened;
                if changed {
                    self.emit_call();
                }
            }
            CallEvent::Speaking(ids) => {
                let parsed: Vec<ClientId> =
                    ids.iter().filter_map(|id| Snowflake::parse(id)).collect();
                if parsed != self.speaking {
                    self.speaking = parsed.clone();
                    self.emit(ClientEvent::Speaking(parsed));
                }
            }
            CallEvent::LocalTalking(talking) => {
                if talking != self.local_talking {
                    self.local_talking = talking;
                    self.emit(ClientEvent::LocalTalking(talking));
                }
            }
            CallEvent::MicLevel(level) => {
                if self.level_meter || self.mic_test {
                    self.emit(ClientEvent::MicLevel(MicLevel {
                        level: level.level,
                        gate_open: level.gate_open,
                        threshold: level.threshold,
                    }));
                }
            }
            CallEvent::E2eeStatus(status) => {
                let next = Encryption {
                    failed: status.fatal.is_some(),
                    call_code: status.call_code,
                    can_decrypt: status.roster.into_iter().map(Snowflake::from).collect(),
                };
                if next != self.encryption {
                    self.encryption = next.clone();
                    self.emit(ClientEvent::Encryption(next));
                }
            }
            CallEvent::DeviceList(lists) => {
                let (inputs, outputs) = map_device_lists(lists);
                if self.devices.inputs != inputs || self.devices.outputs != outputs {
                    self.devices.inputs = inputs;
                    self.devices.outputs = outputs;
                    self.emit(ClientEvent::Devices(self.devices.clone()));
                }
            }
            CallEvent::DeviceNotice(notice) => {
                if apply_device_notice(&mut self.devices, &self.settings.audio, notice) {
                    self.emit(ClientEvent::Devices(self.devices.clone()));
                }
            }
            CallEvent::StreamDirectory(_) | CallEvent::SourcePaused { .. } => {
                // Authoritative remote video state arrives via `SessionEvent::Sources`.
            }
            CallEvent::VideoSinkAdded {
                sink, client, kind, ..
            } => {
                let source = match kind {
                    VideoKind::Stream => VideoSource::Screen,
                    VideoKind::Webcam => VideoSource::Camera,
                };
                let tile = TileKey {
                    client: Snowflake::from(client),
                    source,
                };
                self.sink_to_tile.insert(sink, tile);
            }
            CallEvent::VideoSinkRemoved(sink) => {
                self.sink_to_tile.remove(&sink);
            }
            CallEvent::VideoStats(rows) => {
                let stats: Vec<TileStats> = rows
                    .into_iter()
                    .map(|row| {
                        let tile = self
                            .sink_to_tile
                            .get(&row.sink)
                            .cloned()
                            .unwrap_or_else(|| TileKey {
                                client: Snowflake::from(row.client),
                                source: match row.kind {
                                    VideoKind::Stream => VideoSource::Screen,
                                    VideoKind::Webcam => VideoSource::Camera,
                                },
                            });
                        TileStats {
                            tile,
                            width: row.width,
                            height: row.height,
                            fps: row.presented_fps as f32,
                            hardware: row.hardware,
                            codec: row.codec.name().to_string(),
                        }
                    })
                    .collect();
                self.emit(ClientEvent::TileStats(stats));
            }
            CallEvent::VideoRecoveryNeeded(reason) => {
                self.emit(ClientEvent::VideoOutputLost(reason));
            }
            CallEvent::Share(state) => {
                if self.share_state != state {
                    self.share_state = state.clone();
                    self.emit(ClientEvent::Share(state));
                }
            }
            CallEvent::Camera(state) => {
                if self.camera_state != state {
                    self.camera_state = state.clone();
                    self.emit(ClientEvent::Camera(state));
                }
            }
            CallEvent::ShareSources(listing) => {
                self.emit(ClientEvent::ShareSources(listing));
            }
            CallEvent::SoundApps(listing) => {
                self.emit(ClientEvent::SoundApps(listing));
            }
            CallEvent::Cameras(Listing::Ready(cams)) => {
                if self.devices.cameras != cams {
                    self.devices.cameras = cams;
                    self.emit(ClientEvent::Devices(self.devices.clone()));
                }
            }
            CallEvent::Notice(notice) => {
                self.emit(ClientEvent::Notice(notice));
            }
            CallEvent::RingEvent(RingNotification::Missed(info)) => {
                self.emit(ClientEvent::Notice(Notice::MissedCall {
                    channel: info.channel_id,
                    caller: info.caller_id,
                }));
            }
            CallEvent::RingEvent(RingNotification::Ended(info)) if info.missed => {
                self.emit(ClientEvent::Notice(Notice::MissedCall {
                    channel: info.channel_id,
                    caller: info.caller_id,
                }));
            }
            CallEvent::RingEvent(_)
            | CallEvent::Members(_)
            | CallEvent::ChannelCodecs(_)
            | CallEvent::StreamViewers { .. }
            | CallEvent::SendKeyFramesRequested
            | CallEvent::EventsState { .. }
            | CallEvent::SessionExpired(_)
            | CallEvent::UpdateRequired(_)
            | CallEvent::SessionHeartbeat
            | CallEvent::Sending(_)
            | CallEvent::Cameras(_) => {}
        }
    }

    /// Runs a single call on the persistent `online.link`, forwarding runtime commands and
    /// translating `CallEvent`s while keeping `FetchAvatar`, `Shutdown`, and heartbeats live.
    async fn run_in_call(
        &mut self,
        channel: Channel,
        commands: &mut UnboundedReceiver<ClientCommand>,
    ) -> PostCall {
        // Pause outside-call pickers while the call's own `Sending` owns them.
        self.cameras_one_shot = false;
        self.idle_pickers
            .stop(StdInstant::now(), &mut self.idle_looks);

        let decodes = match self.ensure_decode_probe(commands).await {
            ProbeOutcome::Ready(decodes) => decodes,
            ProbeOutcome::Cancelled => return PostCall::Idle,
            ProbeOutcome::SignOut => return PostCall::SignOut,
            ProbeOutcome::Shutdown(deadline) => return PostCall::Shutdown(deadline),
        };

        // Release outside-call audio completely before the call opens its own devices.
        self.stop_idle_audio(None).await;

        let Some(mut online) = self.online.take() else {
            self.start_idle_audio();
            return PostCall::Idle;
        };
        let epoch = online.epoch;
        let server = online.server.clone();
        let me = online.me.clone();
        let account = online.account.clone();
        let tls = self.tls.clone();

        let (call_cmd_tx, call_cmd_rx) = unbounded_channel::<CallCommand>();
        let (order_tx, order_rx) = unbounded_channel::<SessionOrder>();
        let (call_ev_tx, mut call_ev_rx) = unbounded_channel::<CallEvent>();
        let (sess_ev_tx, mut sess_ev_rx) = unbounded_channel::<SessionEvent>();
        let ui_events: CallEventSink = Arc::new(move |ev| {
            let _ = call_ev_tx.send(ev);
        });
        let session_events: SessionEventSink = Arc::new(move |ev| {
            let _ = sess_ev_tx.send(ev);
        });
        let setup = self.build_call_setup(&server, decodes, ui_events.clone(), session_events);

        // Forward any active picker subscriptions so the picker keeps refreshing in-call.
        if self.share_sources_wanted {
            let _ = call_cmd_tx.send(CallCommand::ListShareSources(true));
        }
        if self.sound_apps_wanted {
            let _ = call_cmd_tx.send(CallCommand::ListSoundApps(true));
        }
        if self.mic_test {
            let _ = call_cmd_tx.send(CallCommand::SetMonitor(true));
        }

        let mut active_channel = channel.id.clone();
        let mut switching_to: Option<ChannelId> = None;
        let mut joined_once = false;
        self.call_state = CallState {
            phase: CallPhase::Joining {
                channel: channel.id.clone(),
            },
            muted: self.muted,
            deafened: self.deafened,
            gagged: false,
            server_deafened: false,
            ended: None,
        };
        self.emit_call();

        online.link.commands = Commands::new(Some(call_cmd_rx));
        online.link.orders = Some(order_rx);
        online.link.set_ui_events(Some(ui_events));
        online.link.bus_terminal = None;
        let call_cancel: CallCancel = online.link.reset_call_controls();

        let mut pending_sign_out = false;
        let mut pending_shutdown: Option<Instant> = None;
        let mut pending_session_notice: Option<SessionNotice> = None;
        let mut pending_next_join: Option<ChannelId> = None;
        let mut user_left = false;

        // Run the call borrowing `online.link` while selecting on outer commands, events, and
        // concurrent background REST completions.
        let call_outcome: Result<(), CallEnd> = {
            let mut call_fut = Box::pin(session::run_call(
                &mut online.link,
                &tls,
                account.clone(),
                &me,
                &channel,
                setup,
            ));

            loop {
                tokio::select! {
                    biased;
                    outcome = &mut call_fut => break outcome,
                    Some(ev) = sess_ev_rx.recv() => {
                        self.on_session_event(ev, &mut active_channel, &mut switching_to);
                    }
                    Some(ev) = call_ev_rx.recv() => {
                        self.on_call_event(ev, &mut active_channel, &mut joined_once);
                    }
                    Some((ev_epoch, next_link)) = self.link_state_rx.recv() => {
                        if ev_epoch == epoch {
                            online.link_state = next_link;
                            let next_account = AccountState::Online {
                                me: me.clone(),
                                server: server.clone(),
                                link: next_link,
                            };
                            self.emit_account(next_account);
                        }
                    }
                    Some((ev_epoch, notice)) = self.session_notices_rx.recv() => {
                        if ev_epoch == epoch {
                            pending_session_notice = Some(notice);
                            call_cancel.cancel_call();
                        }
                    }
                    Some(change) = recv_opt(&mut self.net_watch_rx) => {
                        match change {
                            NetChange::Offline => {
                                let _ = call_cmd_tx.send(CallCommand::NetworkOffline);
                            }
                            NetChange::Online => {
                                let _ = call_cmd_tx.send(CallCommand::NetworkOnline);
                            }
                        }
                    }
                    Some(bg) = self.bg_rx.recv() => {
                        if let Some(dm_ch) = self.handle_bg_result(bg, Some(&order_tx), Some(&me)) {
                            if matches!(self.call_state.phase, CallPhase::Leaving { .. }) {
                                pending_next_join = Some(dm_ch);
                            } else if !joined_once {
                                if dm_ch != active_channel {
                                    pending_next_join = Some(dm_ch);
                                    user_left = true;
                                    self.call_state.phase = CallPhase::Leaving {
                                        channel: active_channel.clone(),
                                    };
                                    self.emit_call();
                                    let _ = call_cmd_tx.send(CallCommand::Leave);
                                }
                            } else if dm_ch != active_channel {
                                switching_to = Some(dm_ch.clone());
                                self.call_state.phase = CallPhase::Switching {
                                    from: active_channel.clone(),
                                    to: dm_ch.clone(),
                                };
                                self.emit_call();
                                let _ = call_cmd_tx.send(CallCommand::SwitchChannel(dm_ch));
                            }
                        }
                    }
                    cmd = commands.recv() => {
                        let Some(cmd) = cmd else {
                            let deadline = Instant::now() + SHUTDOWN_BUDGET;
                            pending_shutdown = Some(deadline);
                            self.call_state.phase = CallPhase::Leaving {
                                channel: active_channel.clone(),
                            };
                            self.emit_call();
                            call_cancel.cancel_shutdown(deadline);
                            break timeout_at(deadline, &mut call_fut)
                                .await
                                .unwrap_or(Ok(()));
                        };
                        match cmd {
                            ClientCommand::Shutdown => {
                                let deadline = Instant::now() + SHUTDOWN_BUDGET;
                                pending_shutdown = Some(deadline);
                                pending_next_join = None;
                                self.call_state.phase = CallPhase::Leaving {
                                    channel: active_channel.clone(),
                                };
                                self.emit_call();
                                call_cancel.cancel_shutdown(deadline);
                                break timeout_at(deadline, &mut call_fut)
                                    .await
                                    .unwrap_or(Ok(()));
                            }
                            ClientCommand::SignOut => {
                                pending_sign_out = true;
                                pending_next_join = None;
                                user_left = true;
                                self.call_state.phase = CallPhase::Leaving {
                                    channel: active_channel.clone(),
                                };
                                self.emit_call();
                                let _ = call_cmd_tx.send(CallCommand::Leave);
                            }
                            ClientCommand::Leave => {
                                pending_next_join = None;
                                user_left = true;
                                self.call_state.phase = CallPhase::Leaving {
                                    channel: active_channel.clone(),
                                };
                                self.emit_call();
                                let _ = call_cmd_tx.send(CallCommand::Leave);
                            }
                            ClientCommand::Join(next_ch) => {
                                if matches!(self.call_state.phase, CallPhase::Leaving { .. }) {
                                    pending_next_join = Some(next_ch);
                                } else if !joined_once {
                                    if next_ch != active_channel {
                                        pending_next_join = Some(next_ch);
                                        user_left = true;
                                        self.call_state.phase = CallPhase::Leaving {
                                            channel: active_channel.clone(),
                                        };
                                        self.emit_call();
                                        let _ = call_cmd_tx.send(CallCommand::Leave);
                                    }
                                } else if next_ch != active_channel {
                                    switching_to = Some(next_ch.clone());
                                    self.call_state.phase = CallPhase::Switching {
                                        from: active_channel.clone(),
                                        to: next_ch.clone(),
                                    };
                                    self.emit_call();
                                    let _ = call_cmd_tx.send(CallCommand::SwitchChannel(next_ch));
                                }
                            }
                            ClientCommand::CallUser(client) => {
                                self.spawn_call_user_with(account.clone(), epoch, client);
                            }
                            ClientCommand::Ring { channel, clients } => {
                                self.spawn_ring_with(account.clone(), epoch, channel, clients);
                            }
                            ClientCommand::DeclineRing(channel) => {
                                let _ = order_tx.send(SessionOrder::ClearIncomingRing {
                                    channel_id: channel.clone(),
                                });
                                self.spawn_decline_ring_with(account.clone(), epoch, channel);
                            }
                            ClientCommand::SetMuted(m) => {
                                self.muted = m;
                                self.call_state.muted = m;
                                self.emit_call();
                                let _ = call_cmd_tx.send(CallCommand::SetMuted(m));
                            }
                            ClientCommand::SetDeafened(d) => {
                                self.deafened = d;
                                self.call_state.deafened = d;
                                self.emit_call();
                                let _ = call_cmd_tx.send(CallCommand::SetDeafened(d));
                            }
                            ClientCommand::SetPttActive(active) => {
                                let _ = call_cmd_tx.send(CallCommand::SetPttActive(active));
                            }
                            ClientCommand::SetPeerAudio { client, level } => {
                                self.settings.set_peer_audio(
                                    &server,
                                    client.as_str(),
                                    level.gain,
                                    level.muted,
                                );
                                self.emit_settings();
                                let _ = call_cmd_tx.send(CallCommand::SetPeerAudio {
                                    client_id: client,
                                    gain: level.gain,
                                    muted: level.muted,
                                });
                            }
                            ClientCommand::SetStreamAudio { client, level } => {
                                self.settings.set_stream_audio(
                                    &server,
                                    client.as_str(),
                                    level.gain,
                                    level.muted,
                                );
                                self.emit_settings();
                                let _ = call_cmd_tx.send(CallCommand::SetStreamAudio {
                                    client_id: client,
                                    gain: level.gain,
                                    muted: level.muted,
                                });
                            }
                            ClientCommand::Watch { tile, on } => {
                                if on {
                                    self.watched.insert(tile.clone());
                                } else {
                                    self.watched.remove(&tile);
                                }
                                let _ = call_cmd_tx.send(CallCommand::Watch { tile, on });
                            }
                            ClientCommand::SetViewRoles(roles) => {
                                self.view_roles = roles.iter().cloned().collect();
                                for source in [VideoSource::Screen, VideoSource::Camera] {
                                    let own = TileKey {
                                        client: me.clone(),
                                        source,
                                    };
                                    if let Some(role) = self.view_roles.get(&own) {
                                        let on = *role != ViewRole::Hidden;
                                        let _ = call_cmd_tx
                                            .send(CallCommand::SetPreview { source, on });
                                    } else if self.watched.contains(&own) {
                                        let _ = call_cmd_tx
                                            .send(CallCommand::SetPreview { source, on: false });
                                    }
                                }
                                let _ = call_cmd_tx.send(CallCommand::SetTileViewRoles(roles));
                            }
                            ClientCommand::RestartVideo => {
                                self.probed_for_layer = false;
                                self.cached_decodes = None;
                                let _ = call_cmd_tx.send(CallCommand::RestartVideo);
                            }
                            ClientCommand::SystemWake => {
                                let _ = call_cmd_tx.send(CallCommand::SystemWake);
                            }
                            ClientCommand::FetchAvatar { client, source } => {
                                self.spawn_fetch_avatar_with(
                                    account.clone(),
                                    epoch,
                                    client,
                                    source,
                                );
                            }
                            ClientCommand::SetAudio(mut next) => {
                                next.clamp();
                                forward_audio_diff(&self.settings.audio, &next, &call_cmd_tx);
                                self.settings.audio = next;
                                self.persist_settings();
                                self.emit_settings();
                            }
                            ClientCommand::SetVideo(next) => {
                                let decode_changed = next.software_only
                                    != self.settings.video.software_only
                                    || next.decode_adapter != self.settings.video.decode_adapter;
                                self.settings.video = next.clone();
                                if decode_changed {
                                    self.probed_for_layer = false;
                                    self.cached_decodes = None;
                                }
                                self.persist_settings();
                                self.emit_settings();
                                let _ = call_cmd_tx.send(CallCommand::SetVideo(next));
                            }
                            ClientCommand::SetKeys(keys) => {
                                self.settings.keys = keys;
                                self.persist_settings();
                                self.emit_settings();
                            }
                            ClientCommand::SetSounds(mut sounds) => {
                                sounds.clamp();
                                self.settings.sounds = sounds;
                                self.persist_settings();
                                self.emit_settings();
                            }
                            ClientCommand::SetInterface(mut iface) => {
                                iface.clamp();
                                self.settings.interface = iface;
                                self.persist_settings();
                                self.emit_settings();
                            }
                            ClientCommand::SetLevelMeter(on) => {
                                self.level_meter = on;
                            }
                            ClientCommand::SetMicTest(on) => {
                                self.mic_test = on;
                                let _ = call_cmd_tx.send(CallCommand::SetMonitor(on));
                            }
                            ClientCommand::PlayCue(cue) => {
                                let _ = call_cmd_tx.send(CallCommand::PlayCue {
                                    cue,
                                    gain: self.settings.sounds.volume,
                                });
                            }
                            ClientCommand::ListShareSources(on) => {
                                self.share_sources_wanted = on;
                                let _ = call_cmd_tx.send(CallCommand::ListShareSources(on));
                            }
                            ClientCommand::ListSoundApps(on) => {
                                self.sound_apps_wanted = on;
                                let _ = call_cmd_tx.send(CallCommand::ListSoundApps(on));
                            }
                            ClientCommand::StartShare(req) => {
                                let _ = call_cmd_tx.send(CallCommand::StartShare(req));
                            }
                            ClientCommand::RetuneShare(opts) => {
                                let _ = call_cmd_tx.send(CallCommand::RetuneShare(opts));
                            }
                            ClientCommand::PauseShare(on) => {
                                let _ = call_cmd_tx.send(CallCommand::PauseShare(on));
                            }
                            ClientCommand::StopShare => {
                                let _ = call_cmd_tx.send(CallCommand::StopShare);
                            }
                            ClientCommand::StartCamera => {
                                let _ = call_cmd_tx.send(CallCommand::StartCamera);
                            }
                            ClientCommand::PauseCamera(on) => {
                                let _ = call_cmd_tx.send(CallCommand::PauseCamera(on));
                            }
                            ClientCommand::StopCamera => {
                                let _ = call_cmd_tx.send(CallCommand::StopCamera);
                            }
                            ClientCommand::SignIn { .. } | ClientCommand::ResumeSession { .. } => {
                                debug!("ignoring sign-in command while in a call");
                            }
                        }
                    }
                }
            }
        };

        // Drain any trailing SessionEvents and CallEvents emitted during teardown.
        while let Ok(ev) = sess_ev_rx.try_recv() {
            self.on_session_event(ev, &mut active_channel, &mut switching_to);
        }
        while let Ok(ev) = call_ev_rx.try_recv() {
            self.on_call_event(ev, &mut active_channel, &mut joined_once);
        }

        online.link.set_ui_events(None);
        online.link.commands = Commands::default();
        online.link.orders = None;
        let updated_dir = self.pending_server_name.take().and_then(|name| {
            online
                .link
                .directory
                .set_server_name(name)
                .then(|| online.link.directory.build())
        });
        let bus_terminal = online.link.bus_terminal.take();
        self.online = Some(online);
        if let Some(dir) = updated_dir {
            self.emit(ClientEvent::Directory(dir));
        }

        let (call_end, post_call) = if let Some(deadline) = pending_shutdown {
            (CallEnd::Left, PostCall::Shutdown(deadline))
        } else if pending_sign_out {
            (CallEnd::SignedOut, PostCall::SignOut)
        } else if let Some(terminal) = bus_terminal {
            let (sign_err, end) = map_bus_terminal(terminal);
            (end, PostCall::SignedOutError(sign_err))
        } else if let Some(notice) = pending_session_notice {
            let (sign_err, end) = match notice {
                SessionNotice::SessionExpired(_) => {
                    (SignInError::SessionExpired, CallEnd::SignedOut)
                }
                SessionNotice::UpdateRequired(msg) => (
                    SignInError::UpdateRequired(msg.clone()),
                    CallEnd::UpdateRequired(msg),
                ),
            };
            (end, PostCall::SignedOutError(sign_err))
        } else if let Some(next_ch) = pending_next_join {
            (CallEnd::Left, PostCall::JoinNext(next_ch))
        } else if user_left {
            (CallEnd::Left, PostCall::Idle)
        } else {
            match call_outcome {
                Ok(()) => (CallEnd::Left, PostCall::Idle),
                Err(end) => (end, PostCall::Idle),
            }
        };

        if joined_once && !matches!(post_call, PostCall::Shutdown(_)) {
            let by = if user_left || matches!(call_end, CallEnd::Left | CallEnd::SignedOut) {
                ChangedBy::Us
            } else {
                ChangedBy::Moderator
            };
            self.emit(ClientEvent::ChannelChanged {
                from: Some(active_channel.clone()),
                to: None,
                by,
            });
        }
        if !matches!(post_call, PostCall::Shutdown(_)) {
            self.reset_call_slices(Some((active_channel, call_end)));
        }

        // Restart outside-call audio once call audio has stopped so leave/end cues and the
        // settings meter/test keep working immediately after the call ends.
        if !matches!(post_call, PostCall::Shutdown(_) | PostCall::JoinNext(_)) {
            self.start_idle_audio();
        }

        // Resume any outside-call pickers that were active before or requested during the call.
        if !matches!(post_call, PostCall::Shutdown(_)) {
            let now = StdInstant::now();
            if self.share_sources_wanted {
                self.idle_pickers
                    .ask(List::ShareSources, true, now, &mut self.idle_looks);
            }
            if self.sound_apps_wanted {
                self.idle_pickers
                    .ask(List::SoundApps, true, now, &mut self.idle_looks);
            }
            self.drain_idle_picker_events();
        }

        post_call
    }
}

#[cfg(test)]
async fn run_client_driver_with_net_rx(
    config: ClientConfig,
    commands: UnboundedReceiver<ClientCommand>,
    events: EventSink,
    net_rx: UnboundedReceiver<NetChange>,
) {
    let mut state = ClientState::new(config, events);
    state.net_watch_rx = Some(net_rx);
    run_client_loop(state, commands, false).await;
}

async fn run_client_driver(
    config: ClientConfig,
    commands: UnboundedReceiver<ClientCommand>,
    events: EventSink,
) {
    let state = ClientState::new(config, events);
    run_client_loop(state, commands, true).await;
}

async fn run_client_loop(
    mut state: ClientState,
    mut commands: UnboundedReceiver<ClientCommand>,
    start_net_watch_on_auth: bool,
) {
    state.auto_net_watch = start_net_watch_on_auth;
    state.emit_settings();
    if let Some(notice) = state.startup_notice.take() {
        state.emit(ClientEvent::Notice(notice));
    }
    state.emit(ClientEvent::Account(AccountState::SignedOut(None)));
    state.emit_call();
    state.start_idle_audio();

    loop {
        // If we are online and Ready with a pending join (e.g. from ResumeSession or Join queued
        // while Leaving/Ready), enter the call immediately.
        if let Some(ch_id) = state.pending_join.take() {
            let lookup = state
                .online
                .as_ref()
                .filter(|o| o.has_ready)
                .map(|o| o.link.directory.channel(&ch_id).cloned());
            match lookup {
                Some(Some(channel)) => {
                    let post = state.run_in_call(channel, &mut commands).await;
                    match post {
                        PostCall::Idle => {}
                        PostCall::JoinNext(next_ch) => {
                            state.pending_join = Some(next_ch);
                        }
                        PostCall::SignOut => {
                            state.sign_out(None, true).await;
                        }
                        PostCall::Shutdown(deadline) => {
                            state.shutdown_all(deadline).await;
                            return;
                        }
                        PostCall::SignedOutError(err) => {
                            state.sign_out(Some(err), false).await;
                        }
                    }
                    continue;
                }
                Some(None) => {
                    state.call_state.ended = Some((ch_id.clone(), CallEnd::ChannelGone));
                    state.emit_call();
                    state.emit(ClientEvent::Notice(Notice::JoinFailed {
                        channel: ch_id,
                        text: "Channel not found".into(),
                    }));
                }
                None => {
                    // Still waiting for initial Ready; keep pending_join until Ready arrives.
                    state.pending_join = Some(ch_id);
                }
            }
        }

        let picker_deadline = state.idle_pickers.deadline().map(Instant::from_std);
        let ring_deadline = state
            .online
            .as_ref()
            .filter(|o| o.link.directory.has_active_rings())
            .map(|_| Instant::now() + Duration::from_millis(RING_TICK_INTERVAL_MS));

        enum IdleInput {
            Command(Option<ClientCommand>),
            AuthDone(Result<Result<AccountSession, AuthError>, tokio::task::JoinError>),
            Bus(Option<BusEvent>),
            SessionNotice(Option<(u64, SessionNotice)>),
            Bg(Option<BgResult>),
            IdleAudio(Option<IdleEvent>),
            Net(Option<NetChange>),
            Look(Option<(LookId, Found)>),
            PickerTick,
            RingTick,
        }

        let input = tokio::select! {
            biased;
            cmd = commands.recv() => IdleInput::Command(cmd),
            auth = async {
                match state.auth_task.as_mut() {
                    Some(task) => (&mut task.handle).await,
                    None => std::future::pending().await,
                }
            } => IdleInput::AuthDone(auth),
            bus = async {
                match state.online.as_mut() {
                    Some(online) => online.link.next_bus_event().await,
                    None => std::future::pending().await,
                }
            } => IdleInput::Bus(bus),
            notice = state.session_notices_rx.recv() => IdleInput::SessionNotice(notice),
            bg = state.bg_rx.recv() => IdleInput::Bg(bg),
            idle_ev = recv_opt(&mut state.idle_audio_rx) => IdleInput::IdleAudio(idle_ev),
            net_ev = recv_opt(&mut state.net_watch_rx) => IdleInput::Net(net_ev),
            look = state.idle_found.recv() => IdleInput::Look(look),
            () = sleep_until_opt(picker_deadline) => IdleInput::PickerTick,
            () = sleep_until_opt(ring_deadline) => IdleInput::RingTick,
        };

        match input {
            IdleInput::Command(None) | IdleInput::Command(Some(ClientCommand::Shutdown)) => {
                let deadline = Instant::now() + SHUTDOWN_BUDGET;
                state.shutdown_all(deadline).await;
                return;
            }
            IdleInput::Command(Some(ClientCommand::SignIn {
                server,
                user,
                password,
            })) => {
                if state.online.is_some() {
                    state.sign_out(None, true).await;
                }
                state.start_sign_in(server, user, password.expose().to_string());
            }
            IdleInput::Command(Some(ClientCommand::ResumeSession {
                server,
                refresh_token,
                call,
            })) => {
                if state.online.is_some() {
                    state.sign_out(None, false).await;
                }
                state.start_resume_session(server, refresh_token.expose().to_string(), call);
            }
            IdleInput::Command(Some(ClientCommand::SignOut)) => {
                state.sign_out(None, true).await;
            }
            IdleInput::Command(Some(ClientCommand::Join(ch_id))) => {
                let Some(online) = &state.online else {
                    state.emit(ClientEvent::Notice(Notice::JoinFailed {
                        channel: ch_id,
                        text: "Not connected to server".into(),
                    }));
                    continue;
                };
                if online.link_state == EventLink::Offline && !online.has_ready {
                    state.emit(ClientEvent::Notice(Notice::JoinFailed {
                        channel: ch_id,
                        text: "Not connected to server".into(),
                    }));
                    continue;
                }
                state.pending_join = Some(ch_id);
            }
            IdleInput::Command(Some(other)) => {
                state.handle_non_call_command(other);
            }
            IdleInput::AuthDone(res) => {
                if let Some(task) = state.auth_task.take() {
                    let result = match res {
                        Ok(r) => r,
                        Err(join_err) => Err(AuthError::Protocol(format!(
                            "sign-in task failed: {join_err}"
                        ))),
                    };
                    state.finish_auth(task.epoch, task.server, task.resume_call, result);
                }
            }
            IdleInput::Bus(Some(bus_ev)) => {
                let mut fatal_err: Option<SignInError> = None;
                let mut next_account: Option<AccountState> = None;
                let mut emit_initial_rings = false;
                // Drain any queued link-state updates recorded by `intake_bus_event`.
                while let Ok((ev_epoch, ls)) = state.link_state_rx.try_recv() {
                    if let Some(online) = state.online.as_mut()
                        && ev_epoch == online.epoch
                    {
                        online.link_state = ls;
                    }
                }
                if let Some(online) = state.online.as_mut() {
                    match bus_ev {
                        BusEvent::Connected { .. } => {
                            online.link_state = EventLink::Connected;
                            if online.has_ready {
                                next_account = Some(AccountState::Online {
                                    me: online.me.clone(),
                                    server: online.server.clone(),
                                    link: EventLink::Connected,
                                });
                            }
                        }
                        BusEvent::Ready { .. } => {
                            let first = !online.has_ready;
                            online.has_ready = true;
                            online.link_state = EventLink::Connected;
                            next_account = Some(AccountState::Online {
                                me: online.me.clone(),
                                server: online.server.clone(),
                                link: EventLink::Connected,
                            });
                            if first {
                                emit_initial_rings = true;
                            }
                        }
                        BusEvent::Reconnecting { attempt, .. } => {
                            online.link_state = EventLink::Reconnecting { attempt };
                            next_account = Some(AccountState::Online {
                                me: online.me.clone(),
                                server: online.server.clone(),
                                link: EventLink::Reconnecting { attempt },
                            });
                        }
                        BusEvent::Offline => {
                            online.link_state = EventLink::Offline;
                            next_account = Some(AccountState::Online {
                                me: online.me.clone(),
                                server: online.server.clone(),
                                link: EventLink::Offline,
                            });
                        }
                        BusEvent::SessionExpired(_) => {
                            fatal_err = Some(SignInError::SessionExpired);
                        }
                        BusEvent::UpdateRequired(msg) => {
                            fatal_err = Some(SignInError::UpdateRequired(msg));
                        }
                        BusEvent::ClosedFatal { code, reason } => {
                            fatal_err = Some(map_close_sign_in_error(code, reason));
                        }
                        BusEvent::Frame(_) => {}
                    }
                }
                if let Some(err) = fatal_err {
                    state.sign_out(Some(err), false).await;
                } else {
                    if emit_initial_rings && let Some(online) = &state.online {
                        state.emit(ClientEvent::Rings(online.link.directory.build_rings()));
                        state.refresh_cameras_once();
                    }
                    if let Some(acct) = next_account {
                        state.emit_account(acct);
                    }
                }
            }
            IdleInput::Bus(None) => {
                if state.online.is_some() {
                    state
                        .sign_out(Some(SignInError::Other("event bus stopped".into())), false)
                        .await;
                }
            }
            IdleInput::SessionNotice(Some((ev_epoch, notice))) => {
                if ev_epoch == state.session_gen {
                    let err = match notice {
                        SessionNotice::SessionExpired(_) => SignInError::SessionExpired,
                        SessionNotice::UpdateRequired(msg) => SignInError::UpdateRequired(msg),
                    };
                    state.sign_out(Some(err), false).await;
                }
            }
            IdleInput::SessionNotice(None) => {}
            IdleInput::Bg(Some(bg)) => {
                if let Some(dm_ch) = state.handle_bg_result(bg, None, None) {
                    state.pending_join = Some(dm_ch);
                }
            }
            IdleInput::Bg(None) => {}
            IdleInput::IdleAudio(Some(ev)) => {
                state.on_idle_audio_event(ev);
            }
            IdleInput::IdleAudio(None) => {
                state.idle_audio_rx = None;
            }
            IdleInput::Net(Some(change)) => {
                if let Some(online) = &state.online {
                    match change {
                        NetChange::Offline => online.link.events.notify_offline(),
                        NetChange::Online => online.link.events.notify_online(),
                    }
                }
            }
            IdleInput::Net(None) => {
                state.net_watch_rx = None;
            }
            IdleInput::Look(Some((id, found))) => {
                let _ = state.idle_pickers.found(id, found, StdInstant::now());
                state.drain_idle_picker_events();
            }
            IdleInput::Look(None) => {}
            IdleInput::PickerTick => {
                state
                    .idle_pickers
                    .tick(StdInstant::now(), &mut state.idle_looks);
                state.drain_idle_picker_events();
            }
            IdleInput::RingTick => {
                if let Some(online) = state.online.as_mut() {
                    let changes = online
                        .link
                        .directory
                        .tick_rings(&BTreeSet::new(), unix_now_ms());
                    let notes: Vec<RingNotification> = changes.ring_notes.clone();
                    online.link.emit_directory_changes(changes);
                    for note in notes {
                        match note {
                            RingNotification::Missed(info) => {
                                state.emit(ClientEvent::Notice(Notice::MissedCall {
                                    channel: info.channel_id,
                                    caller: info.caller_id,
                                }));
                            }
                            RingNotification::Ended(info) if info.missed => {
                                state.emit(ClientEvent::Notice(Notice::MissedCall {
                                    channel: info.channel_id,
                                    caller: info.caller_id,
                                }));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
}

async fn sleep_until_opt(at: Option<Instant>) {
    match at {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn recv_opt<T>(rx: &mut Option<UnboundedReceiver<T>>) -> Option<T> {
    match rx.as_mut() {
        Some(channel) => channel.recv().await,
        None => std::future::pending().await,
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn map_auth_error(err: AuthError) -> SignInError {
    match err {
        AuthError::Refused {
            status,
            code,
            message,
        } => {
            if status == 429 || code == "rate_limited" {
                SignInError::RateLimited
            } else if status == 401 || code == "invalid_credentials" {
                SignInError::WrongPassword
            } else if code.contains("ban")
                || (status == 403 && message.to_lowercase().contains("ban"))
            {
                SignInError::Banned(message)
            } else if !message.is_empty() {
                SignInError::Other(message)
            } else {
                SignInError::Other(code)
            }
        }
        AuthError::SessionExpired(_) => SignInError::SessionExpired,
        AuthError::UpdateRequired(msg) => SignInError::UpdateRequired(msg),
        AuthError::Transient(msg) | AuthError::Redirect(msg) | AuthError::Protocol(msg) => {
            SignInError::BadServer(msg)
        }
    }
}

fn map_close_sign_in_error(code: CloseCode, reason: String) -> SignInError {
    match code {
        CloseCode::Kicked => SignInError::Kicked(reason),
        CloseCode::Banned => SignInError::Banned(reason),
        CloseCode::Replaced => SignInError::ReplacedElsewhere,
        CloseCode::UpdateRequired => SignInError::UpdateRequired(reason),
        CloseCode::AuthFailed => SignInError::SessionExpired,
        _ => SignInError::Other(reason),
    }
}

fn map_bus_terminal(terminal: BusTerminal) -> (SignInError, CallEnd) {
    match terminal {
        BusTerminal::SessionExpired(_) => (SignInError::SessionExpired, CallEnd::SignedOut),
        BusTerminal::UpdateRequired(msg) => (
            SignInError::UpdateRequired(msg.clone()),
            CallEnd::UpdateRequired(msg),
        ),
        BusTerminal::ClosedFatal { code, reason } => {
            let call_end = match code {
                CloseCode::Kicked => CallEnd::Kicked,
                CloseCode::Banned => CallEnd::Banned,
                CloseCode::Replaced => CallEnd::Replaced,
                CloseCode::UpdateRequired => CallEnd::UpdateRequired(reason.clone()),
                CloseCode::AuthFailed => CallEnd::SignedOut,
                _ => CallEnd::Failed(reason.clone()),
            };
            (map_close_sign_in_error(code, reason), call_end)
        }
    }
}

fn forward_audio_diff(
    prev: &AudioSettings,
    next: &AudioSettings,
    tx: &UnboundedSender<CallCommand>,
) {
    if prev.input_device != next.input_device {
        let _ = tx.send(CallCommand::SetInputDevice(Device::parse(
            &next.input_device,
        )));
    }
    if prev.output_device != next.output_device {
        let _ = tx.send(CallCommand::SetOutputDevice(Device::parse(
            &next.output_device,
        )));
    }
    if prev.echo_reference != next.echo_reference {
        let _ = tx.send(CallCommand::SetEchoReference(capture_echo_reference(
            next.echo_reference,
        )));
    }
    if (prev.master_volume - next.master_volume).abs() > f32::EPSILON {
        let _ = tx.send(CallCommand::SetMasterVolume(next.master_volume));
    }
    if prev.input_mode != next.input_mode {
        let _ = tx.send(CallCommand::SetInputMode(capture_input_mode(
            next.input_mode,
        )));
    }
    let prev_mic = prev.to_capture_settings();
    let next_mic = next.to_capture_settings();
    if prev_mic != next_mic {
        let _ = tx.send(CallCommand::SetMicSettings(next_mic));
    }
    if prev.attenuation != next.attenuation {
        let _ = tx.send(CallCommand::SetStreamAttenuation(next.attenuation));
    }
}

fn map_device_lists(lists: DeviceLists) -> (Vec<DeviceEntry>, Vec<DeviceEntry>) {
    let inputs = lists
        .inputs
        .into_iter()
        .map(|d| DeviceEntry {
            id: d.id,
            name: d.name,
            is_default: d.default,
        })
        .collect();
    let outputs = lists
        .outputs
        .into_iter()
        .map(|d| DeviceEntry {
            id: d.id,
            name: d.name,
            is_default: d.default,
        })
        .collect();
    (inputs, outputs)
}

fn trouble_when_open(chosen: Device, opened_id: Option<&str>) -> Option<DeviceTrouble> {
    match chosen {
        Device::Id(id) if opened_id != Some(id.as_str()) => {
            Some(DeviceTrouble::UsingDefault { chosen: id })
        }
        _ => None,
    }
}

fn apply_device_notice(
    state: &mut DeviceState,
    audio: &AudioSettings,
    notice: DeviceNotice,
) -> bool {
    let (way, chosen) = match &notice {
        DeviceNotice::DeviceState { way, .. } | DeviceNotice::Stream { way, .. } => {
            let chosen = match way {
                Way::Input => audio.input_device_parsed(),
                Way::Output => audio.output_device_parsed(),
                Way::Reference | Way::Devices => return false,
            };
            (*way, chosen)
        }
        DeviceNotice::Reopen(note) => {
            let chosen = match note.way {
                Way::Input => audio.input_device_parsed(),
                Way::Output => audio.output_device_parsed(),
                Way::Reference | Way::Devices => return false,
            };
            (note.way, chosen)
        }
        DeviceNotice::EchoReference(_) => return false,
    };

    let slot = match way {
        Way::Input => &mut state.input_trouble,
        Way::Output => &mut state.output_trouble,
        Way::Reference | Way::Devices => return false,
    };

    let next = match notice {
        DeviceNotice::DeviceState {
            state: AudioDeviceState::Open,
            id,
            ..
        } => trouble_when_open(chosen, id.as_deref()),
        DeviceNotice::DeviceState {
            state: AudioDeviceState::Lost,
            ..
        } => {
            // Preserve a more specific error (Denied / InUse / Failed) already reported by the
            // stream or revival state machine instead of overwriting it with generic None_.
            if matches!(slot, None | Some(DeviceTrouble::UsingDefault { .. })) {
                Some(DeviceTrouble::None_)
            } else {
                return false;
            }
        }
        DeviceNotice::Stream { event, .. } => match event {
            StreamEvent::Opened { device_id } | StreamEvent::DefaultChanged { device_id } => {
                trouble_when_open(chosen, Some(device_id.as_str()))
            }
            StreamEvent::NoDevice => Some(DeviceTrouble::None_),
            StreamEvent::DeviceLost { .. } => {
                if matches!(slot, None | Some(DeviceTrouble::UsingDefault { .. })) {
                    Some(DeviceTrouble::None_)
                } else {
                    return false;
                }
            }
            StreamEvent::Failed(message) => Some(classify_device_error(Some(message))),
        },
        DeviceNotice::Reopen(note) => match note.state {
            ReopenState::Reopened { device_id, .. } => {
                trouble_when_open(chosen, device_id.as_deref())
            }
            ReopenState::WaitingForDevice { .. } => Some(DeviceTrouble::None_),
            ReopenState::Down | ReopenState::Unstable { .. } | ReopenState::Retrying => {
                Some(classify_device_error(note.error.or(note.reason)))
            }
        },
        DeviceNotice::EchoReference(_) => return false,
    };

    if *slot != next {
        *slot = next;
        true
    } else {
        false
    }
}

fn classify_device_error(detail: Option<String>) -> DeviceTrouble {
    let text = detail.unwrap_or_else(|| "device error".into());
    let lower = text.to_lowercase();
    if lower.contains("in use")
        || lower.contains("busy")
        || lower.contains("exclusive")
        || lower.contains("device_in_use")
        || lower.contains("0x8889000a")
    {
        DeviceTrouble::InUse
    } else if lower.contains("denied")
        || lower.contains("permission")
        || lower.contains("access")
        || lower.contains("0x80070005")
        || lower.contains("eacces")
        || lower.contains("eperm")
    {
        DeviceTrouble::Denied
    } else if lower.contains("no device")
        || lower.contains("not found")
        || lower.contains("0x80070490")
    {
        DeviceTrouble::None_
    } else {
        DeviceTrouble::Failed(text)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use futures_util::{SinkExt, StreamExt};
    use pylon_call_api::{
        AccountState, CallPhase, ClientCommand, ClientEvent, EventLink, ResumeCall, Secret,
        SignInError,
    };
    use pylon_voice_signal::events::op;
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::{
            mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
            watch,
        },
        time::{sleep, timeout},
    };
    use tokio_tungstenite::{
        MaybeTlsStream, accept_async,
        tungstenite::{
            Message,
            protocol::{CloseFrame, frame::coding::CloseCode as WsCloseCode},
        },
    };

    use super::*;
    use crate::settings::SettingsFile;

    const ME: &str = "100";
    const PEER: &str = "200";
    const LOBBY: &str = "383686472366030848";
    const ROOM_2: &str = "383686472366030849";
    const DM_CH: &str = "383686472366030850";
    const NEW_DM_CH: &str = "383686472366030899";
    const WAIT: Duration = Duration::from_secs(10);

    fn sf(s: &str) -> Snowflake {
        Snowflake::parse(s).unwrap()
    }

    #[derive(Clone)]
    struct Gate(Arc<watch::Sender<bool>>);

    impl Gate {
        fn new(open: bool) -> Self {
            Self(Arc::new(watch::channel(open).0))
        }

        fn shut(&self) {
            self.0.send_replace(false);
        }

        async fn passed(&self) {
            let mut rx = self.0.subscribe();
            let _ = rx.wait_for(|v| *v).await;
        }
    }

    #[derive(Clone)]
    enum RingHttpResponse {
        Ok(Vec<String>),
        RateLimited(String),
        Error(u16, String),
    }

    #[derive(Default)]
    struct ServerBehavior {
        login_delay: Duration,
        ticket_delay: Duration,
        leave_delay: Duration,
        avatar_delay: Duration,
        avatar_bytes: Vec<u8>,
        create_dm_delay: Duration,
        create_dm_error: Option<String>,
        ring_delay: Duration,
        ring_responses: Mutex<std::collections::VecDeque<RingHttpResponse>>,
        decline_delay: Duration,
        decline_error: Option<String>,
    }

    struct FakeCluster {
        api_base: String,
        ws_url: String,
        login_count: Arc<AtomicUsize>,
        refresh_count: Arc<AtomicUsize>,
        logout_count: Arc<AtomicUsize>,
        logout_auth: Arc<Mutex<Option<String>>>,
        ws_connect_count: Arc<AtomicUsize>,
        timeline: Arc<Mutex<Vec<&'static str>>>,
        ops: UnboundedReceiver<Value>,
        asked: UnboundedReceiver<Value>,
        ws_push: Arc<Mutex<Option<UnboundedSender<Message>>>>,
        dial: Gate,
    }

    impl FakeCluster {
        async fn start(behavior: ServerBehavior) -> Self {
            let behavior = Arc::new(behavior);
            let login_count = Arc::new(AtomicUsize::new(0));
            let refresh_count = Arc::new(AtomicUsize::new(0));
            let logout_count = Arc::new(AtomicUsize::new(0));
            let logout_auth = Arc::new(Mutex::new(None));
            let ws_connect_count = Arc::new(AtomicUsize::new(0));
            let timeline = Arc::new(Mutex::new(Vec::<&'static str>::new()));
            let dial = Gate::new(true);

            // 1. Fake /voice server.
            let (asked_tx, asked) = unbounded_channel();
            let voice_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let voice_endpoint = format!("ws://{}", voice_listener.local_addr().unwrap());
            tokio::spawn({
                let dial = dial.clone();
                let timeline = Arc::clone(&timeline);
                async move {
                    while let Ok((stream, _)) = voice_listener.accept().await {
                        let _ = asked_tx.send(json!("dialed"));
                        dial.passed().await;
                        let Ok(ws) = accept_async(MaybeTlsStream::Plain(stream)).await else {
                            continue;
                        };
                        tokio::spawn(run_fake_voice(ws, asked_tx.clone(), Arc::clone(&timeline)));
                    }
                }
            });

            // 2. Fake /ws event server.
            let (ops_tx, ops) = unbounded_channel();
            let ws_push = Arc::new(Mutex::new(None));
            let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ws_url = format!("ws://{}/ws?v=1", ws_listener.local_addr().unwrap());
            tokio::spawn({
                let ws_connect_count = Arc::clone(&ws_connect_count);
                let ws_push = Arc::clone(&ws_push);
                let timeline = Arc::clone(&timeline);
                let behavior = Arc::clone(&behavior);
                async move {
                    while let Ok((stream, _)) = ws_listener.accept().await {
                        ws_connect_count.fetch_add(1, Ordering::SeqCst);
                        let Ok(ws) = accept_async(MaybeTlsStream::Plain(stream)).await else {
                            continue;
                        };
                        tokio::spawn(run_fake_events(
                            ws,
                            ops_tx.clone(),
                            Arc::clone(&ws_push),
                            voice_endpoint.clone(),
                            Arc::clone(&timeline),
                            Arc::clone(&behavior),
                        ));
                    }
                }
            });

            // 3. Fake HTTP API server.
            let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let api_base = format!("http://{}", http_listener.local_addr().unwrap());
            tokio::spawn({
                let login_count = Arc::clone(&login_count);
                let refresh_count = Arc::clone(&refresh_count);
                let logout_count = Arc::clone(&logout_count);
                let logout_auth = Arc::clone(&logout_auth);
                let timeline = Arc::clone(&timeline);
                let behavior = Arc::clone(&behavior);
                async move {
                    while let Ok((stream, _)) = http_listener.accept().await {
                        let login_count = Arc::clone(&login_count);
                        let refresh_count = Arc::clone(&refresh_count);
                        let logout_count = Arc::clone(&logout_count);
                        let logout_auth = Arc::clone(&logout_auth);
                        let timeline = Arc::clone(&timeline);
                        let behavior = Arc::clone(&behavior);
                        tokio::spawn(async move {
                            handle_fake_http(
                                stream,
                                login_count,
                                refresh_count,
                                logout_count,
                                logout_auth,
                                timeline,
                                behavior,
                            )
                            .await;
                        });
                    }
                }
            });

            Self {
                api_base,
                ws_url,
                login_count,
                refresh_count,
                logout_count,
                logout_auth,
                ws_connect_count,
                timeline,
                ops,
                asked,
                ws_push,
                dial,
            }
        }

        fn client_config(
            &self,
            settings_path: PathBuf,
            on_refresh_token: Option<RefreshTokenSink>,
        ) -> ClientConfig {
            ClientConfig {
                settings_path,
                device_name: "pylon-test".into(),
                video_output: None,
                on_refresh_token,
                audio_backend: AudioBackend::Test,
                via: TestRoutes {
                    voice_via: None,
                    media_via: None,
                    api_base: Some(self.api_base.clone()),
                    ws_url: Some(self.ws_url.clone()),
                    test_sources: true,
                },
            }
        }

        async fn next_op(&mut self) -> Value {
            timeout(WAIT, self.ops.recv())
                .await
                .expect("timed out waiting for /ws op")
                .expect("ops channel closed")
        }

        async fn wait_asked(&mut self, name: &str) -> Value {
            let fut = async {
                loop {
                    let v = self.asked.recv().await.expect("asked channel closed");
                    if v == json!(name) {
                        return v;
                    }
                    if let Some(inner) = v.get(name) {
                        return inner.clone();
                    }
                }
            };
            timeout(WAIT, fut)
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for /voice {name}"))
        }

        fn push_ws_json(&self, frame: Value) {
            let tx = self.ws_push.lock().unwrap().clone().expect("ws connected");
            tx.send(Message::text(frame.to_string())).unwrap();
        }

        fn close_ws(&self, code: u16, reason: &str) {
            let tx = self.ws_push.lock().unwrap().clone().expect("ws connected");
            tx.send(Message::Close(Some(CloseFrame {
                code: WsCloseCode::from(code),
                reason: reason.into(),
            })))
            .unwrap();
        }
    }

    async fn handle_fake_http(
        mut stream: tokio::net::TcpStream,
        login_count: Arc<AtomicUsize>,
        refresh_count: Arc<AtomicUsize>,
        logout_count: Arc<AtomicUsize>,
        logout_auth: Arc<Mutex<Option<String>>>,
        timeline: Arc<Mutex<Vec<&'static str>>>,
        behavior: Arc<ServerBehavior>,
    ) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end;
        loop {
            let Ok(n) = stream.read(&mut tmp).await else {
                return;
            };
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = head.lines();
        let req_line = lines.next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();
        let mut content_len = 0usize;
        let mut auth_header = None;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse().unwrap_or(0);
                } else if k.eq_ignore_ascii_case("authorization") {
                    auth_header = Some(v.trim().to_string());
                }
            }
        }
        while buf.len() < header_end + content_len {
            let Ok(n) = stream.read(&mut tmp).await else {
                return;
            };
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        let now = unix_now_ms();
        let (status, content_type, body_bytes): (u16, &str, Vec<u8>) =
            match (method.as_str(), path.as_str()) {
                ("POST", "/auth/login") => {
                    if !behavior.login_delay.is_zero() {
                        sleep(behavior.login_delay).await;
                    }
                    let n = login_count.fetch_add(1, Ordering::SeqCst) + 1;
                    let body = json!({
                        "access_token": format!("at-login-{n}"),
                        "access_expires_at": now + 900_000,
                        "refresh_token": format!("rt-login-{n}"),
                        "refresh_expires_at": now + 86_400_000,
                        "server_time": now,
                        "client": { "id": ME, "name": "alice" }
                    });
                    (200, "application/json", body.to_string().into_bytes())
                }
                ("POST", "/auth/refresh") => {
                    let n = refresh_count.fetch_add(1, Ordering::SeqCst) + 1;
                    let body = json!({
                        "access_token": format!("at-refresh-{n}"),
                        "access_expires_at": now + 900_000,
                        "refresh_token": format!("rt-refresh-{n}"),
                        "refresh_expires_at": now + 86_400_000,
                        "server_time": now,
                        "client": { "id": ME, "name": "alice" }
                    });
                    (200, "application/json", body.to_string().into_bytes())
                }
                ("POST", "/auth/logout") => {
                    logout_count.fetch_add(1, Ordering::SeqCst);
                    *logout_auth.lock().unwrap() = auth_header;
                    timeline.lock().unwrap().push("http_logout");
                    (204, "application/json", Vec::new())
                }
                ("GET", "/server") => {
                    let body = json!({ "name": "Loopback Guild" });
                    (200, "application/json", body.to_string().into_bytes())
                }
                ("GET", p) if p.starts_with("/files/") => {
                    if !behavior.avatar_delay.is_zero() {
                        sleep(behavior.avatar_delay).await;
                    }
                    (200, "image/png", behavior.avatar_bytes.clone())
                }
                ("POST", "/channels/dm") => {
                    if !behavior.create_dm_delay.is_zero() {
                        sleep(behavior.create_dm_delay).await;
                    }
                    if let Some(msg) = &behavior.create_dm_error {
                        let body = json!({ "code": "dm_failed", "message": msg });
                        (500, "application/json", body.to_string().into_bytes())
                    } else {
                        let body = json!({
                            "id": NEW_DM_CH,
                            "name": "bob",
                            "type": "dm",
                            "participant_ids": [ME, PEER]
                        });
                        (200, "application/json", body.to_string().into_bytes())
                    }
                }
                ("POST", p) if p.ends_with("/call/ring") => {
                    if !behavior.ring_delay.is_zero() {
                        sleep(behavior.ring_delay).await;
                    }
                    let next = behavior.ring_responses.lock().unwrap().pop_front();
                    match next {
                        Some(RingHttpResponse::Ok(rung)) => {
                            let body = json!({ "rung": rung });
                            (200, "application/json", body.to_string().into_bytes())
                        }
                        Some(RingHttpResponse::RateLimited(msg)) => {
                            let body = json!({ "code": "rate_limited", "message": msg });
                            (429, "application/json", body.to_string().into_bytes())
                        }
                        Some(RingHttpResponse::Error(code, msg)) => {
                            let body = json!({ "code": "ring_error", "message": msg });
                            (code, "application/json", body.to_string().into_bytes())
                        }
                        None => {
                            let body = json!({ "rung": [PEER] });
                            (200, "application/json", body.to_string().into_bytes())
                        }
                    }
                }
                ("POST", p) if p.ends_with("/call/decline") => {
                    if !behavior.decline_delay.is_zero() {
                        sleep(behavior.decline_delay).await;
                    }
                    if let Some(msg) = &behavior.decline_error {
                        let body = json!({ "code": "decline_error", "message": msg });
                        (500, "application/json", body.to_string().into_bytes())
                    } else {
                        (204, "application/json", Vec::new())
                    }
                }
                _ => (404, "application/json", b"{}".to_vec()),
            };

        let header = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body_bytes.len()
        );
        let _ = stream.write_all(header.as_bytes()).await;
        if !body_bytes.is_empty() {
            let _ = stream.write_all(&body_bytes).await;
        }
    }

    async fn run_fake_events(
        ws: net::Ws,
        ops: UnboundedSender<Value>,
        ws_push: Arc<Mutex<Option<UnboundedSender<Message>>>>,
        voice_endpoint: String,
        timeline: Arc<Mutex<Vec<&'static str>>>,
        behavior: Arc<ServerBehavior>,
    ) {
        let (mut out, mut into) = ws.split();
        let (tx, mut rx) = unbounded_channel::<Message>();
        *ws_push.lock().unwrap() = Some(tx.clone());
        let writer = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if out.send(msg).await.is_err() {
                    return;
                }
            }
        });
        let mut seq = 1u64;
        while let Some(Ok(Message::Text(text))) = into.next().await {
            let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let op_num = frame["op"].as_u64().unwrap_or(0) as u32;
            match op_num {
                op::IDENTIFY => {
                    let _ = tx.send(Message::text(
                        json!({
                            "op": op::IDENTIFIED,
                            "data": {
                                "session_id": "3001",
                                "resumed": false,
                                "heartbeat_interval_ms": 10_000,
                            }
                        })
                        .to_string(),
                    ));
                    let _ = tx.send(Message::text(
                        json!({
                            "op": op::DISPATCH,
                            "seq": seq,
                            "event": "Ready",
                            "data": {
                                "clients": [
                                    { "id": ME, "name": "alice" },
                                    { "id": PEER, "name": "bob", "avatar": "/files/avatars/200/slow.png" }
                                ],
                                "presences": [
                                    { "client_id": ME, "status": "online" },
                                    { "client_id": PEER, "status": "online" }
                                ],
                                "voice_states": [],
                                "channels": [
                                    { "id": LOBBY, "name": "Lobby", "type": "voice", "position": 0 },
                                    { "id": ROOM_2, "name": "Room 2", "type": "voice", "position": 1 },
                                    { "id": DM_CH, "name": "bob", "type": "dm", "participant_ids": [ME, PEER] }
                                ]
                            }
                        })
                        .to_string(),
                    ));
                    seq += 1;
                }
                op::HEARTBEAT => {
                    let _ = tx.send(Message::text(
                        json!({ "op": op::HEARTBEAT_ACK }).to_string(),
                    ));
                }
                op::VOICE_STATE_UPDATE => {
                    let _ = ops.send(frame.clone());
                    let nonce = frame["nonce"].as_str().unwrap_or("").to_string();
                    let self_mute = frame["data"]["self_mute"].as_bool().unwrap_or(false);
                    let self_deaf = frame["data"]["self_deaf"].as_bool().unwrap_or(false);
                    // Omitted `channel_id` updates mute/deafen flags without leaving or re-joining.
                    if frame["data"].get("channel_id").is_none() {
                        continue;
                    }
                    let ch = frame["data"]["channel_id"].as_str().map(str::to_owned);
                    let Some(ch_id) = ch else {
                        timeline.lock().unwrap().push("op5_leave");
                        if !behavior.leave_delay.is_zero() {
                            sleep(behavior.leave_delay).await;
                        }
                        let _ = tx.send(Message::text(
                            json!({
                                "op": op::DISPATCH,
                                "seq": seq,
                                "event": "VoiceStateUpdate",
                                "data": {
                                    "client_id": ME,
                                    "channel_id": Value::Null,
                                    "self_mute": false,
                                    "self_deaf": false,
                                    "server_mute": false,
                                    "server_deaf": false,
                                    "connected": false
                                }
                            })
                            .to_string(),
                        ));
                        seq += 1;
                        continue;
                    };
                    let _ = tx.send(Message::text(
                        json!({
                            "op": op::DISPATCH,
                            "seq": seq,
                            "event": "VoiceStateUpdate",
                            "data": {
                                "client_id": ME,
                                "channel_id": ch_id,
                                "self_mute": self_mute,
                                "self_deaf": self_deaf,
                                "server_mute": false,
                                "server_deaf": false,
                                "connected": true
                            }
                        })
                        .to_string(),
                    ));
                    seq += 1;
                    let tx_t = tx.clone();
                    let endpoint = voice_endpoint.clone();
                    let delay = behavior.ticket_delay;
                    tokio::spawn(async move {
                        if !delay.is_zero() {
                            sleep(delay).await;
                        }
                        let _ = tx_t.send(Message::text(
                            json!({
                                "op": op::VOICE_TICKET,
                                "nonce": nonce,
                                "data": {
                                    "ticket": "voice-ticket-1",
                                    "voice_endpoint": endpoint,
                                    "channel_id": ch_id,
                                    "expires_in_ms": 20_000
                                }
                            })
                            .to_string(),
                        ));
                    });
                }
                _ => {
                    let _ = ops.send(frame);
                }
            }
        }
        writer.abort();
    }

    async fn run_fake_voice(
        ws: net::Ws,
        asked: UnboundedSender<Value>,
        timeline: Arc<Mutex<Vec<&'static str>>>,
    ) {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let (mut out, mut into) = ws.split();
        let (tx, mut rx) = unbounded_channel::<Message>();
        let writer = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if out.send(msg).await.is_err() {
                    return;
                }
            }
        });
        let seq = Arc::new(AtomicUsize::new(1));
        let say = {
            let tx = tx.clone();
            let seq = Arc::clone(&seq);
            move |ev: Value| {
                let n = seq.fetch_add(1, Ordering::SeqCst);
                let _ = tx.send(Message::text(json!({ "seq": n, "ev": ev }).to_string()));
            }
        };
        static GROUPS: AtomicUsize = AtomicUsize::new(1);
        while let Some(Ok(Message::Text(text))) = into.next().await {
            let Ok(request) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let _ = asked.send(request.clone());
            let Some((name, body)) = request.as_object().and_then(|o| o.iter().next()) else {
                continue;
            };
            match name.as_str() {
                "Identify" => {
                    let router = include_str!("../testdata/router-rtp-capabilities-dev-node.json");
                    let router: Value = serde_json::from_str(router).unwrap();
                    let started =
                        json!({ "ev": { "Session": { "id": "9", "resume_token": "x" } } });
                    let _ = tx.send(Message::text(started.to_string()));
                    say(json!({ "RoutingParams": { "router_capabilities": router } }));
                }
                "SetCapabilities" => {
                    say(json!({
                        "Channel": {
                            "channel_id": LOBBY,
                            "clients": [PEER],
                            "sources": [],
                            "speakers": [],
                            "group": {
                                "ciphersuite": 1,
                                "external_sender": fake_external_sender(),
                                "format": 1
                            }
                        }
                    }));
                }
                "Sync" => say(json!({ "Done": { "callback": body["callback"] } })),
                "CreateTransport" => say(json!({
                    "Transport": {
                        "transport": body["new_transport"],
                        "parameters": crate::media::tests::node_transport(port),
                    }
                })),
                "ConnectTransport" => say(json!({
                    "TransportConnected": { "transport": body["transport"] }
                })),
                "CloseTransport" => {
                    timeline.lock().unwrap().push("close_transport");
                    say(json!({
                        "TransportClosed": { "transport": body["transport"] }
                    }));
                }
                "CreateSource" => say(json!({
                    "Source": {
                        "node": body["new_node"],
                        "kind": { "type": "Microphone" },
                    }
                })),
                "Group" if body.get("KeyPackage").is_some() => {
                    let id = fake_base64(&GROUPS.fetch_add(1, Ordering::SeqCst).to_be_bytes());
                    say(json!({ "Group": { "CreateGroup": { "group_id": id } } }));
                }
                _ => {}
            }
        }
        writer.abort();
    }

    fn fake_external_sender() -> String {
        let mut bytes = vec![32];
        bytes.extend([7; 32]);
        bytes.extend([0, 1, 4]);
        bytes.extend(b"node");
        fake_base64(&bytes)
    }

    fn fake_base64(bytes: &[u8]) -> String {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for chunk in bytes.chunks(3) {
            let bits = (0..3).fold(0, |bits, n| {
                bits << 8 | u32::from(*chunk.get(n).unwrap_or(&0))
            });
            for n in 0..4 {
                text.push(match n <= chunk.len() {
                    true => DIGITS[(bits >> (18 - n * 6) & 63) as usize] as char,
                    false => '=',
                });
            }
        }
        text
    }

    fn temp_settings_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("pylon-client-test-{tag}-{nanos}.json"))
    }

    async fn wait_event<F>(rx: &mut UnboundedReceiver<ClientEvent>, mut pred: F) -> ClientEvent
    where
        F: FnMut(&ClientEvent) -> bool,
    {
        timeout(WAIT, async {
            loop {
                let ev = rx.recv().await.expect("event stream closed unexpectedly");
                if pred(&ev) {
                    return ev;
                }
            }
        })
        .await
        .expect("timed out waiting for expected ClientEvent")
    }

    #[tokio::test]
    async fn two_calls_in_one_session_without_relogin() {
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let tokens = Arc::new(Mutex::new(Vec::<String>::new()));
        let tokens_c = Arc::clone(&tokens);
        let settings_path = temp_settings_path("two-calls");
        let config = cluster.client_config(
            settings_path.clone(),
            Some(Arc::new(move |tok| tokens_c.lock().unwrap().push(tok))),
        );
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(config, cmd_rx, sink));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();

        let mut online_connected = false;
        let mut saw_server_name = false;
        timeout(WAIT, async {
            while !(online_connected && saw_server_name) {
                let ev = ev_rx.recv().await.expect("event stream closed");
                if matches!(
                    ev,
                    ClientEvent::Account(AccountState::Online {
                        link: EventLink::Connected,
                        ..
                    })
                ) {
                    online_connected = true;
                }
                if matches!(&ev, ClientEvent::Directory(dir) if dir.server_name == "Loopback Guild")
                {
                    saw_server_name = true;
                }
            }
        })
        .await
        .expect("expected Online(Connected) and Directory with server_name");
        assert_eq!(tokens.lock().unwrap().as_slice(), ["rt-login-1"]);

        // First call: Lobby (unmuted).
        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        let op5_1 = cluster.next_op().await;
        assert_eq!(op5_1["data"]["channel_id"], LOBBY);
        assert_eq!(op5_1["data"]["self_mute"], json!(false));
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel },
                    ..
                }) if *channel == sf(LOBBY)
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Leave).unwrap();
        let leave_1 = cluster.next_op().await;
        assert!(leave_1["data"]["channel_id"].is_null());
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::None,
                    ..
                })
            )
        })
        .await;

        // Toggle mute while idle; verify it persists into the second call without re-logging in.
        cmd_tx.send(ClientCommand::SetMuted(true)).unwrap();
        cmd_tx.send(ClientCommand::Join(sf(ROOM_2))).unwrap();
        let op5_2 = cluster.next_op().await;
        assert_eq!(op5_2["data"]["channel_id"], ROOM_2);
        assert_eq!(op5_2["data"]["self_mute"], json!(true));
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel },
                    muted: true,
                    ..
                }) if *channel == sf(ROOM_2)
            )
        })
        .await;

        assert_eq!(cluster.login_count.load(Ordering::SeqCst), 1);
        assert_eq!(cluster.ws_connect_count.load(Ordering::SeqCst), 1);

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn resume_session_joins_with_requested_mute_and_deafen() {
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let tokens = Arc::new(Mutex::new(Vec::<String>::new()));
        let tokens_c = Arc::clone(&tokens);
        let settings_path = temp_settings_path("resume");
        let config = cluster.client_config(
            settings_path.clone(),
            Some(Arc::new(move |tok| tokens_c.lock().unwrap().push(tok))),
        );
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(config, cmd_rx, sink));

        cmd_tx
            .send(ClientCommand::ResumeSession {
                server: "loopback.test".into(),
                refresh_token: Secret::new("rt-prev".into()),
                call: Some(ResumeCall {
                    channel: sf(LOBBY),
                    muted: true,
                    deafened: true,
                    watched: Vec::new(),
                }),
            })
            .unwrap();

        let op5 = cluster.next_op().await;
        assert_eq!(op5["op"], op::VOICE_STATE_UPDATE);
        assert_eq!(op5["data"]["channel_id"], LOBBY);
        assert_eq!(op5["data"]["self_mute"], json!(true));
        assert_eq!(op5["data"]["self_deaf"], json!(true));
        assert_eq!(cluster.login_count.load(Ordering::SeqCst), 0);
        assert_eq!(cluster.refresh_count.load(Ordering::SeqCst), 1);
        assert_eq!(tokens.lock().unwrap().as_slice(), ["rt-refresh-1"]);

        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel },
                    muted: true,
                    deafened: true,
                    ..
                }) if *channel == sf(LOBBY)
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn shutdown_during_stuck_connect_ends_within_budget_and_in_call_sends_op5_first() {
        // Part A: stuck connect ends well within the 9 s budget.
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        cluster.dial.shut();
        let settings_a = temp_settings_path("shutdown-stuck");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_a.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster.wait_asked("dialed").await;

        let shutdown_started = StdInstant::now();
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        assert!(
            shutdown_started.elapsed() < Duration::from_secs(5),
            "stuck-connect shutdown took {:?}",
            shutdown_started.elapsed()
        );
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_a);

        // Part B: shutdown while in a live call sends op 5 leave BEFORE CloseTransport.
        let mut cluster_b = FakeCluster::start(ServerBehavior::default()).await;
        let settings_b = temp_settings_path("shutdown-op5");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner_b = tokio::spawn(run_client(
            cluster_b.client_config(settings_b.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;
        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster_b.wait_asked("CreateSource").await;

        let shutdown_b_started = StdInstant::now();
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        assert!(shutdown_b_started.elapsed() < Duration::from_secs(5));
        timeout(WAIT, runner_b).await.unwrap().unwrap();

        let timeline = cluster_b.timeline.lock().unwrap().clone();
        assert_eq!(
            timeline.first().copied(),
            Some("op5_leave"),
            "Shutdown in a call must send op 5 leave before closing transports: {timeline:?}"
        );
        assert!(
            timeline.contains(&"close_transport"),
            "expected CloseTransport during shutdown: {timeline:?}"
        );
        // Shutdown must NOT call /auth/logout (session stays alive for crash-recovery).
        assert_eq!(cluster_b.logout_count.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_file(settings_b);
    }

    #[tokio::test]
    async fn heartbeat_runs_uninterrupted_across_signin_join_connect_and_leave() {
        let mut cluster = FakeCluster::start(ServerBehavior {
            login_delay: Duration::from_millis(1_250),
            ticket_delay: Duration::from_millis(1_250),
            leave_delay: Duration::from_millis(1_250),
            ..ServerBehavior::default()
        })
        .await;
        let settings_path = temp_settings_path("heartbeat");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let beats = Arc::new(Mutex::new(Vec::<StdInstant>::new()));
        let beats_c = Arc::clone(&beats);
        let sink: EventSink = Arc::new(move |ev| {
            if matches!(ev, ClientEvent::Heartbeat) {
                beats_c.lock().unwrap().push(StdInstant::now());
            }
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { .. },
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Leave).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::None,
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();

        let recorded = beats.lock().unwrap().clone();
        assert!(
            recorded.len() >= 4,
            "expected at least 4 heartbeats across 3.75 s of sign-in/join/leave, got {}",
            recorded.len()
        );
        for pair in recorded.windows(2) {
            let gap = pair[1].saturating_duration_since(pair[0]);
            assert!(
                gap < Duration::from_millis(1_600),
                "heartbeat stalled for {gap:?}"
            );
        }
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn sign_out_during_call_leaves_voice_clears_rings_and_calls_auth_logout() {
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("signout");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        // Deliver an active incoming ring before joining so SignOut must clear it.
        cluster.push_ws_json(json!({
            "op": op::DISPATCH,
            "seq": 50,
            "event": "CallRinging",
            "data": {
                "channel_id": DM_CH,
                "caller_id": PEER,
                "deadline": unix_now_ms() + 60_000
            }
        }));
        wait_event(
            &mut ev_rx,
            |ev| matches!(ev, ClientEvent::Rings(r) if r.incoming.len() == 1),
        )
        .await;

        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster.wait_asked("CreateSource").await;

        cmd_tx.send(ClientCommand::SignOut).unwrap();

        let mut cleared_rings = false;
        timeout(WAIT, async {
            loop {
                let ev = ev_rx.recv().await.unwrap();
                if let ClientEvent::Rings(r) = &ev
                    && r.incoming.is_empty()
                    && r.outgoing.is_none()
                {
                    cleared_rings = true;
                }
                if matches!(ev, ClientEvent::Account(AccountState::SignedOut(None))) {
                    break;
                }
            }
        })
        .await
        .expect("SignOut did not reach SignedOut(None)");

        assert!(cleared_rings, "SignOut must emit cleared Rings");
        assert_eq!(cluster.logout_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            cluster.logout_auth.lock().unwrap().as_deref(),
            Some("Bearer at-login-1")
        );
        let timeline = cluster.timeline.lock().unwrap().clone();
        let leave_pos = timeline
            .iter()
            .position(|e| *e == "op5_leave")
            .expect("expected op5_leave on SignOut");
        let logout_pos = timeline
            .iter()
            .position(|e| *e == "http_logout")
            .expect("expected http_logout on SignOut");
        assert!(
            leave_pos < logout_pos,
            "SignOut must leave the voice call before calling /auth/logout: {timeline:?}"
        );

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn fetch_avatar_runs_concurrently_without_stalling_voice_or_heartbeats() {
        let png_stub = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut cluster = FakeCluster::start(ServerBehavior {
            avatar_delay: Duration::from_millis(2_200),
            avatar_bytes: png_stub.clone(),
            ..ServerBehavior::default()
        })
        .await;
        let settings_path = temp_settings_path("avatar");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let beats = Arc::new(Mutex::new(Vec::<StdInstant>::new()));
        let beats_c = Arc::clone(&beats);
        let sink: EventSink = Arc::new(move |ev| {
            if matches!(ev, ClientEvent::Heartbeat) {
                beats_c.lock().unwrap().push(StdInstant::now());
            }
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        let _join_op5 = cluster.next_op().await;
        cluster.wait_asked("CreateSource").await;

        let started = StdInstant::now();
        let beats_before = beats.lock().unwrap().len();
        cmd_tx
            .send(ClientCommand::FetchAvatar {
                client: sf(PEER),
                source: "/files/avatars/200/slow.png".into(),
            })
            .unwrap();
        // Immediately send a call command while the 2.2 s avatar HTTP fetch is in flight.
        cmd_tx.send(ClientCommand::SetMuted(true)).unwrap();
        let mute_op5 = cluster.next_op().await;
        assert_eq!(mute_op5["data"]["self_mute"], json!(true));
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "in-call mute update was stalled behind slow avatar fetch: {:?}",
            started.elapsed()
        );

        let avatar_ev = wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Avatar { .. })).await;
        match avatar_ev {
            ClientEvent::Avatar {
                client,
                source,
                bytes,
            } => {
                assert_eq!(client, sf(PEER));
                assert_eq!(source, "/files/avatars/200/slow.png");
                assert_eq!(bytes.as_deref(), Some(png_stub.as_slice()));
            }
            _ => unreachable!(),
        }
        let beats_after = beats.lock().unwrap().len();
        assert!(
            beats_after >= beats_before + 2,
            "heartbeats stalled during 2.2 s avatar fetch (before={beats_before}, after={beats_after})"
        );

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn fatal_kicked_close_and_outside_call_pickers_transition_cleanly() {
        let cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("kicked-pickers");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        // Listing share sources and sound apps works even while signed out / outside a call.
        cmd_tx.send(ClientCommand::ListShareSources(true)).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::ShareSources(Listing::Ready(_) | Listing::Failed(_))
            )
        })
        .await;
        cmd_tx.send(ClientCommand::ListShareSources(false)).unwrap();
        cmd_tx.send(ClientCommand::ListSoundApps(true)).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::SoundApps(Listing::Ready(_) | Listing::Failed(_))
            )
        })
        .await;
        cmd_tx.send(ClientCommand::ListSoundApps(false)).unwrap();

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        // Fatal 4006 Kicked close transitions cleanly back to SignedOut(Some(Kicked(..))).
        cluster.close_ws(4006, "removed by admin");
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::SignedOut(Some(SignInError::Kicked(reason))))
                    if reason.contains("removed by admin")
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn settings_corrupt_file_is_renamed_and_emits_settings_reset_notice() {
        let dir = std::env::temp_dir().join(format!(
            "pylon-settings-corrupt-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("settings.json");
        std::fs::write(&settings_path, "{ not valid json !!!").unwrap();

        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let config = ClientConfig {
            settings_path: settings_path.clone(),
            device_name: "pylon-test".into(),
            video_output: None,
            on_refresh_token: None,
            audio_backend: AudioBackend::Test,
            via: TestRoutes::default(),
        };
        let runner = tokio::spawn(run_client(config, cmd_rx, sink));

        let reset = timeout(Duration::from_secs(2), async {
            loop {
                let ev = ev_rx.recv().await.expect("event stream");
                if let ClientEvent::Notice(Notice::SettingsReset { kept_as }) = ev {
                    return kept_as;
                }
            }
        })
        .await;
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        let _ = timeout(WAIT, runner).await;
        let kept_as = reset.expect("expected Notice::SettingsReset for corrupt settings.json");
        assert!(
            kept_as.starts_with("settings.json.bad-"),
            "unexpected backup name: {kept_as}"
        );
        let backup = dir.join(&kept_as);
        assert!(backup.exists(), "backup file {backup:?} must exist");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "{ not valid json !!!"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn settings_newer_version_file_is_left_untouched_on_disk_after_in_memory_changes() {
        let dir = std::env::temp_dir().join(format!(
            "pylon-settings-newer-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("settings.json");
        let original = r#"{ "version": 99, "audio": { "master_volume": 1.5 } }"#;
        std::fs::write(&settings_path, original).unwrap();

        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let config = ClientConfig {
            settings_path: settings_path.clone(),
            device_name: "pylon-test".into(),
            video_output: None,
            on_refresh_token: None,
            audio_backend: AudioBackend::Test,
            via: TestRoutes::default(),
        };
        let runner = tokio::spawn(run_client(config, cmd_rx, sink));

        // Mutate settings in memory and shut down cleanly.
        let iface = pylon_call_api::InterfaceSettings {
            sidebar_width: 320.0,
            ..Default::default()
        };
        cmd_tx.send(ClientCommand::SetInterface(iface)).unwrap();
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        let mut saw_notice = false;
        while let Ok(Some(ev)) = timeout(Duration::from_secs(2), ev_rx.recv()).await {
            if matches!(ev, ClientEvent::Notice(Notice::SettingsNotSaved(_))) {
                saw_notice = true;
            }
            if matches!(ev, ClientEvent::Ended) {
                break;
            }
        }
        let _ = timeout(WAIT, runner).await;

        assert!(
            saw_notice,
            "expected a one-time notice when running on defaults for newer settings version"
        );
        assert_eq!(
            std::fs::read_to_string(&settings_path).unwrap(),
            original,
            "newer-version settings.json must never be overwritten or renamed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn settings_changes_are_debounced_off_call_thread_and_flushed_on_shutdown() {
        let dir = std::env::temp_dir().join(format!(
            "pylon-settings-debounce-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("settings.json");

        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let config = ClientConfig {
            settings_path: settings_path.clone(),
            device_name: "pylon-test".into(),
            video_output: None,
            on_refresh_token: None,
            audio_backend: AudioBackend::Test,
            via: TestRoutes::default(),
        };
        let runner = tokio::spawn(run_client(config, cmd_rx, sink));

        let iface = pylon_call_api::InterfaceSettings {
            sidebar_width: 300.0,
            ..Default::default()
        };
        cmd_tx.send(ClientCommand::SetInterface(iface)).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(ev, ClientEvent::Settings(s) if (s.interface.sidebar_width - 300.0).abs() < 0.5)
        })
        .await;
        // Immediately after the settings slice is emitted, the debounced 500 ms writer has NOT
        // written settings.json synchronously on the client loop thread.
        assert!(
            !settings_path.exists(),
            "settings.json was written synchronously before the 500 ms debounce elapsed"
        );

        // Shutdown flushes the pending write immediately without waiting out the full debounce.
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let saved = NativeSettings::load(&settings_path).unwrap();
        assert!((saved.interface.sidebar_width - 300.0).abs() < 0.5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn client_video_on_demand_states_capabilities_without_auto_watch_and_supports_tile_roles()
    {
        // With video_output provided (non-safe mode), run_client must state video capabilities
        // in SetCapabilities even though no kinds are auto-watched, and Watch/SetViewRoles must
        // work by TileKey for both shares and cameras.
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("video-on-demand");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let mut config = cluster.client_config(settings_path.clone(), None);
        config.video_output = Some(Box::new(|_, _| {
            Err("software test output not needed for capability check".into())
        }));
        let runner = tokio::spawn(run_client(config, cmd_rx, sink));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        let caps = cluster.wait_asked("SetCapabilities").await;
        let codecs = caps["capabilities"]["codecs"]
            .as_array()
            .expect("codecs array");
        let has_video_codec = codecs.iter().any(|c| c["kind"] == "video");
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
        assert!(
            has_video_codec,
            "client with video output enabled must state video receive capabilities even with no auto-watched kinds: {codecs:?}"
        );
    }

    #[tokio::test]
    async fn local_sound_ring_emits_from_captured_microphone_while_unmuted() {
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("local-sound");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;
        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster.wait_asked("CreateSource").await;

        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::LocalSound(true))).await;

        // Muting must immediately turn off the local speaking ring.
        cmd_tx.send(ClientCommand::SetMuted(true)).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(ev, ClientEvent::LocalSound(false))
        })
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn starting_dm_call_marks_online_participants_ringing_and_in_call_ring_updates_and_notifies()
     {
        let behavior = ServerBehavior {
            ring_responses: Mutex::new(std::collections::VecDeque::from([
                RingHttpResponse::Ok(vec![PEER.into()]),
                RingHttpResponse::Ok(vec![]),
                RingHttpResponse::RateLimited("slow down".into()),
                RingHttpResponse::Error(500, "node down".into()),
            ])),
            decline_error: Some("decline refused".into()),
            ..ServerBehavior::default()
        };
        let mut cluster = FakeCluster::start(behavior).await;
        let settings_path = temp_settings_path("dm-ring");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        // Starting an empty DM call must immediately mark non-offline participants ringing.
        cmd_tx.send(ClientCommand::Join(sf(DM_CH))).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Rings(rings)
                    if rings
                        .outgoing
                        .as_ref()
                        .is_some_and(|(ch, list)| *ch == sf(DM_CH) && list.contains(&sf(PEER)))
            )
        })
        .await;
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel },
                    ..
                }) if *channel == sf(DM_CH)
            )
        })
        .await;

        // 1. In-call ring success updates outgoing rings even while in a call.
        cmd_tx
            .send(ClientCommand::Ring {
                channel: sf(DM_CH),
                clients: vec![sf(PEER)],
            })
            .unwrap();
        // 2. Empty rung list emits Notice::NotAvailable(PEER).
        cmd_tx
            .send(ClientCommand::Ring {
                channel: sf(DM_CH),
                clients: vec![sf(PEER)],
            })
            .unwrap();
        wait_event(
            &mut ev_rx,
            |ev| matches!(ev, ClientEvent::Notice(Notice::NotAvailable(id)) if *id == sf(PEER)),
        )
        .await;

        // 3. HTTP 429 emits Notice::RingLimited.
        cmd_tx
            .send(ClientCommand::Ring {
                channel: sf(DM_CH),
                clients: vec![sf(PEER)],
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(ev, ClientEvent::Notice(Notice::RingLimited(msg)) if msg.contains("slow down"))
        })
        .await;

        // 4. HTTP 500 emits Notice::RingFailed.
        cmd_tx
            .send(ClientCommand::Ring {
                channel: sf(DM_CH),
                clients: vec![sf(PEER)],
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(ev, ClientEvent::Notice(Notice::RingFailed { client, .. }) if *client == sf(PEER))
        })
        .await;

        // 5. Failed decline emits Notice::DeclineFailed.
        cmd_tx.send(ClientCommand::DeclineRing(sf(DM_CH))).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(ev, ClientEvent::Notice(Notice::DeclineFailed(_)))
        })
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn rest_ring_delayed_10s_never_stalls_in_call_voice_or_heartbeats() {
        let behavior = ServerBehavior {
            ring_delay: Duration::from_secs(10),
            ring_responses: Mutex::new(std::collections::VecDeque::from([RingHttpResponse::Ok(
                vec![PEER.into()],
            )])),
            ..ServerBehavior::default()
        };
        let mut cluster = FakeCluster::start(behavior).await;
        let settings_path = temp_settings_path("slow-ring-10s");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let beats = Arc::new(Mutex::new(Vec::<StdInstant>::new()));
        let beats_c = Arc::clone(&beats);
        let sink: EventSink = Arc::new(move |ev| {
            if matches!(ev, ClientEvent::Heartbeat) {
                beats_c.lock().unwrap().push(StdInstant::now());
            }
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        let _join_op5 = cluster.next_op().await;
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { .. },
                    ..
                })
            )
        })
        .await;

        let beats_before = beats.lock().unwrap().len();
        let started = StdInstant::now();
        // Fire a ring whose HTTP response takes 10 s.
        cmd_tx
            .send(ClientCommand::Ring {
                channel: sf(DM_CH),
                clients: vec![sf(PEER)],
            })
            .unwrap();
        // Voice state update and heartbeats must proceed immediately while the 10 s REST request
        // is still pending in the background.
        cmd_tx.send(ClientCommand::SetMuted(true)).unwrap();
        let mute_op5 = cluster.next_op().await;
        assert_eq!(mute_op5["data"]["self_mute"], json!(true));
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "in-call voice frame was stalled behind 10 s ring REST call: {:?}",
            started.elapsed()
        );
        sleep(Duration::from_millis(2_200)).await;
        let beats_after = beats.lock().unwrap().len();
        assert!(
            beats_after >= beats_before + 2,
            "heartbeats stalled while 10 s ring REST call was in flight (before={beats_before}, after={beats_after})"
        );

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn call_user_while_in_call_registers_new_dm_and_marks_recipient_ringing() {
        // Part A: CallUser while idle creates DM, joins it, and marks online peer ringing.
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("call-user");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::CallUser(sf(PEER))).unwrap();
        let op5 = cluster.next_op().await;
        assert_eq!(op5["data"]["channel_id"], NEW_DM_CH);
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Rings(rings)
                    if rings
                        .outgoing
                        .as_ref()
                        .is_some_and(|(ch, list)| *ch == sf(NEW_DM_CH) && list.contains(&sf(PEER)))
            )
        })
        .await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel },
                    ..
                }) if *channel == sf(NEW_DM_CH)
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);

        // Part B: CallUser while already in LOBBY registers the new DM channel in Directory,
        // switches into it, and marks the online recipient ringing.
        let mut cluster_in = FakeCluster::start(ServerBehavior::default()).await;
        let settings_in = temp_settings_path("call-user-in-call");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster_in.client_config(settings_in.clone(), None),
            cmd_rx,
            sink,
        ));
        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;
        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        let _join_op5 = cluster_in.next_op().await;
        cluster_in.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel },
                    ..
                }) if *channel == sf(LOBBY)
            )
        })
        .await;

        cmd_tx.send(ClientCommand::CallUser(sf(PEER))).unwrap();
        let switch_op5 = cluster_in.next_op().await;
        assert_eq!(switch_op5["data"]["channel_id"], NEW_DM_CH);
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Rings(rings)
                    if rings
                        .outgoing
                        .as_ref()
                        .is_some_and(|(ch, list)| *ch == sf(NEW_DM_CH) && list.contains(&sf(PEER)))
            )
        })
        .await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { channel },
                    ..
                }) if *channel == sf(NEW_DM_CH)
            )
        })
        .await;
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_in);

        // Part C: CallUser failure emits Notice::CallFailed.
        let fail_cluster = FakeCluster::start(ServerBehavior {
            create_dm_error: Some("dm creation refused".into()),
            ..ServerBehavior::default()
        })
        .await;
        let settings_fail = temp_settings_path("call-user-fail");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            fail_cluster.client_config(settings_fail.clone(), None),
            cmd_rx,
            sink,
        ));
        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;
        cmd_tx.send(ClientCommand::CallUser(sf(PEER))).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(ev, ClientEvent::Notice(Notice::CallFailed { client, .. }) if *client == sf(PEER))
        })
        .await;
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_fail);
    }

    #[test]
    fn device_trouble_maps_fallback_to_default_no_device_and_preserves_specific_errors() {
        let mut state = DeviceState::default();
        let audio = AudioSettings {
            input_device: "usb-mic".into(),
            output_device: "usb-dac".into(),
            ..AudioSettings::default()
        };

        // Selected device "usb-mic" falls back to default "built-in" -> UsingDefault.
        assert!(apply_device_notice(
            &mut state,
            &audio,
            DeviceNotice::DeviceState {
                way: Way::Input,
                state: AudioDeviceState::Open,
                id: Some("built-in".into()),
                name: Some("Built-in Mic".into()),
            },
        ));
        assert_eq!(
            state.input_trouble,
            Some(DeviceTrouble::UsingDefault {
                chosen: "usb-mic".into(),
            })
        );

        // When the chosen device itself opens, trouble clears.
        assert!(apply_device_notice(
            &mut state,
            &audio,
            DeviceNotice::DeviceState {
                way: Way::Input,
                state: AudioDeviceState::Open,
                id: Some("usb-mic".into()),
                name: Some("USB Mic".into()),
            },
        ));
        assert_eq!(state.input_trouble, None);

        // StreamEvent::NoDevice maps to DeviceTrouble::None_.
        assert!(apply_device_notice(
            &mut state,
            &audio,
            DeviceNotice::Stream {
                way: Way::Input,
                event: StreamEvent::NoDevice,
                name: None,
            },
        ));
        assert_eq!(state.input_trouble, Some(DeviceTrouble::None_));

        // StreamEvent::Failed("permission denied") followed by DeviceState::Lost preserves Denied.
        assert!(apply_device_notice(
            &mut state,
            &audio,
            DeviceNotice::Stream {
                way: Way::Input,
                event: StreamEvent::Failed("permission denied".into()),
                name: Some("USB Mic".into()),
            },
        ));
        assert!(!apply_device_notice(
            &mut state,
            &audio,
            DeviceNotice::DeviceState {
                way: Way::Input,
                state: AudioDeviceState::Lost,
                id: Some("usb-mic".into()),
                name: Some("USB Mic".into()),
            },
        ));
        assert_eq!(state.input_trouble, Some(DeviceTrouble::Denied));

        // InUse and Failed classification on output side via ReopenNote.
        assert!(apply_device_notice(
            &mut state,
            &audio,
            DeviceNotice::Reopen(pylon_voice_audio::ReopenNote {
                way: Way::Output,
                device: Device::Id("usb-dac".into()),
                state: ReopenState::Down,
                reason: Some("AUDCLNT_E_DEVICE_IN_USE".into()),
                attempts: 1,
                error: None,
            }),
        ));
        assert_eq!(state.output_trouble, Some(DeviceTrouble::InUse));

        assert!(apply_device_notice(
            &mut state,
            &audio,
            DeviceNotice::Reopen(pylon_voice_audio::ReopenNote {
                way: Way::Output,
                device: Device::Id("usb-dac".into()),
                state: ReopenState::Retrying,
                reason: None,
                attempts: 2,
                error: Some("driver crashed".into()),
            }),
        ));
        assert_eq!(
            state.output_trouble,
            Some(DeviceTrouble::Failed("driver crashed".into()))
        );
    }

    #[tokio::test]
    async fn video_settings_software_only_and_decode_adapter_avoid_reprobing_cached_none() {
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("video-settings");
        let mut initial = NativeSettings::default();
        initial.video.decode_adapter = Some("no-such-adapter-xyz".into());
        initial.video.software_only = false;
        initial.save_atomic(&settings_path).unwrap();

        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let mut config = cluster.client_config(settings_path.clone(), None);
        let seen_adapters = Arc::new(Mutex::new(Vec::<(bool, DecodeAdapter)>::new()));
        let seen_c = Arc::clone(&seen_adapters);
        config.video_output = Some(Box::new(move |probe, adapter| {
            let all_sw = probe.decode.iter().all(|s| !s.hardware && s.software);
            seen_c.lock().unwrap().push((all_sw, adapter.clone()));
            Err("test video output".into())
        }));
        let runner = tokio::spawn(run_client(config, cmd_rx, sink));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        // Enable software_only and verify software decode probe is handed to VideoOutputBuilder
        // with no hardware decoders claimed.
        let mut video = initial.video.clone();
        video.software_only = true;
        cmd_tx.send(ClientCommand::SetVideo(video)).unwrap();
        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { .. },
                    ..
                })
            )
        })
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);

        let seen = seen_adapters.lock().unwrap().clone();
        assert!(
            !seen.is_empty() && seen[0].0,
            "expected software-only decode probe to be handed to video output builder: {seen:?}"
        );
        // When software_only is true, adapter should be System (not a stale GPU adapter name).
        assert_eq!(seen[0].1, DecodeAdapter::System);
    }

    #[tokio::test]
    async fn idle_audio_delivers_devices_levels_and_cues_outside_call_and_hands_off_around_call() {
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("idle-audio");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        // 1. Even before signing in, IdleAudio announces live test device lists.
        let devices = wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Devices(d) if !d.inputs.is_empty() && !d.outputs.is_empty()
            )
        })
        .await;
        assert!(matches!(devices, ClientEvent::Devices(_)));

        // 2. Outside a call: SetLevelMeter streams non-zero MicLevel, and PlayCue plays cleanly.
        cmd_tx.send(ClientCommand::SetLevelMeter(true)).unwrap();
        wait_event(
            &mut ev_rx,
            |ev| matches!(ev, ClientEvent::MicLevel(l) if l.level > 0.0),
        )
        .await;
        cmd_tx
            .send(ClientCommand::PlayCue(pylon_call_api::Cue::Connected))
            .unwrap();
        cmd_tx.send(ClientCommand::SetMicTest(true)).unwrap();

        // 3. Sign in and join a call: IdleAudio stops before call opens audio; in-call PlayCue
        //    routes to VoiceAudio::play_cue.
        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;
        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { .. },
                    ..
                })
            )
        })
        .await;
        cmd_tx
            .send(ClientCommand::PlayCue(pylon_call_api::Cue::SomeoneJoined))
            .unwrap();

        // 4. Leave the call: IdleAudio restarts automatically, restoring level meter and playing
        //    post-call cues.
        cmd_tx.send(ClientCommand::Leave).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::None,
                    ..
                })
            )
        })
        .await;
        cmd_tx
            .send(ClientCommand::PlayCue(pylon_call_api::Cue::Disconnected))
            .unwrap();
        // Drain stale queued events, then verify fresh non-zero MicLevel arrives from restarted IdleAudio.
        while ev_rx.try_recv().is_ok() {}
        wait_event(
            &mut ev_rx,
            |ev| matches!(ev, ClientEvent::MicLevel(l) if l.level > 0.0),
        )
        .await;

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);
    }

    #[tokio::test]
    async fn network_route_watcher_drives_offline_and_online_and_system_wake() {
        let mut cluster = FakeCluster::start(ServerBehavior::default()).await;
        let settings_path = temp_settings_path("net-watch");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client(
            cluster.client_config(settings_path.clone(), None),
            cmd_rx,
            sink,
        ));

        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;

        // SystemWake while idle resets the stale event socket and reconnects immediately.
        let connects_before = cluster.ws_connect_count.load(Ordering::SeqCst);
        cmd_tx.send(ClientCommand::SystemWake).unwrap();
        timeout(WAIT, async {
            while cluster.ws_connect_count.load(Ordering::SeqCst) <= connects_before {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("SystemWake must reconnect the event bus");

        // SystemWake while in a call forwards into the call session and triggers voice recovery.
        cmd_tx.send(ClientCommand::Join(sf(LOBBY))).unwrap();
        cluster.wait_asked("CreateSource").await;
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Call(CallState {
                    phase: CallPhase::Connected { .. },
                    ..
                })
            )
        })
        .await;
        let connects_in_call = cluster.ws_connect_count.load(Ordering::SeqCst);
        cmd_tx.send(ClientCommand::SystemWake).unwrap();
        timeout(WAIT, async {
            while cluster.ws_connect_count.load(Ordering::SeqCst) <= connects_in_call {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("SystemWake in-call must reconnect the event bus");

        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_path);

        // NetChange::Offline drives EventLink::Offline and NetChange::Online reconnects to Connected.
        let cluster_net = FakeCluster::start(ServerBehavior::default()).await;
        let settings_net = temp_settings_path("net-offline-online");
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let (net_tx, net_rx) = unbounded_channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        });
        let runner = tokio::spawn(run_client_driver_with_net_rx(
            cluster_net.client_config(settings_net.clone(), None),
            cmd_rx,
            sink,
            net_rx,
        ));
        cmd_tx
            .send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "alice".into(),
                password: Secret::new("secret".into()),
            })
            .unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;
        net_tx.send(NetChange::Offline).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Offline,
                    ..
                })
            )
        })
        .await;
        net_tx.send(NetChange::Online).unwrap();
        wait_event(&mut ev_rx, |ev| {
            matches!(
                ev,
                ClientEvent::Account(AccountState::Online {
                    link: EventLink::Connected,
                    ..
                })
            )
        })
        .await;
        cmd_tx.send(ClientCommand::Shutdown).unwrap();
        wait_event(&mut ev_rx, |ev| matches!(ev, ClientEvent::Ended)).await;
        timeout(WAIT, runner).await.unwrap().unwrap();
        let _ = std::fs::remove_file(settings_net);
    }
}
