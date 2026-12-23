// Live state controller for `pylon-client`.
//
// Owns `ClientModel`, the background `pylon-core` channel, the active `VideoLayerHandle` and its
// `RecoveryDriver`, display wake inhibition, decoded avatar images, permanent `TileId` mappings,
// hidden-tile placement bookkeeping, active-call file persistence, and graceful quit/shutdown.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gpui::{Context, EventEmitter, RenderImage};
use pylon_call_api::{
    AccountState, CallPhase, ChannelId, ClientCommand, ClientCore, ClientEvent, ClientId,
    KeyAction, KeyEvent, KeyName, KeySettings, NativeSettings, ResumeCall, Secret, ShareState,
    SinkId, StoredInputMode, TileKey, VideoSource,
};
use pylon_call_core::{AudioBackend, ClientConfig, DecodeAdapter, RefreshTokenSink, TestRoutes};
use pylon_client_host::{
    awake::DisplayAwake,
    crash::{unbiased_now_ms, wall_now_ms},
    heartbeat::WorkerPulse,
    layer_glue::{CurrentLayer, WindowHandles, output_on, use_for_call, video_output_builder},
    parent,
    program::APP_ID,
    recovery_driver::{Attempted, Recovered, RecoveryDriver},
    supervisor::{self, RESTART_NORMAL_EXIT_CODE},
};
use pylon_client_state::{
    Action, Changed, ClientModel, HostChange, KeySource as StateKeySource, Page, SettingsTab,
    StartHost, VideoState, WindowHost,
};
use pylon_global_keys::{
    ComboMatcher, GlobalKeys, KeySource, KeySourceMerger, Modifiers as KeyModifiers, ParentWindow,
};
use pylon_ui::avatar::decode_avatar_image;
use pylon_video_layer::{
    GPU_OPEN_DEADLINE, LogicalRect, ScaleFit, TileId, TilePlacement, VideoLayerConfig,
    VideoLayerHandle,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::{
    call_file::{ClientActiveCall, resolve_restart_call},
    cli::{Cli, ProcessRole},
    fixture::apply_fixture,
};

/// How often the video layer is polled for device loss and picture dimensions.
const LAYER_CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// Periodic 1 s model tick for visible timers and expiry checks.
const MODEL_TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Maximum wait for `ClientEvent::Ended` after `on_window_should_close` sends `Shutdown`.
const QUIT_WAIT_LIMIT: Duration = Duration::from_secs(9);

/// Polling interval while waiting for graceful shutdown to finish.
const QUIT_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Maximum wait inside `App::on_app_quit` (Windows `WM_ENDSESSION` budget).
const APP_QUIT_WAIT_LIMIT: Duration = Duration::from_millis(200);

/// Emitted by `ClientApp` whenever the model changes, carrying the exact `Changed` bitmask so
/// each subscribed view repaints only when its own slice changed.
#[derive(Clone, Copy, Debug)]
pub struct ModelChanged(pub Changed);

impl EventEmitter<ModelChanged> for ClientApp {}

/// JSON-line control command accepted when `--test-hooks` is enabled.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ControlCommand {
    Mute {
        #[serde(default)]
        on: Option<bool>,
    },
    Deafen {
        #[serde(default)]
        on: Option<bool>,
    },
    Join {
        channel: String,
    },
    Leave,
    Watch {
        #[serde(default)]
        client: Option<String>,
        #[serde(default)]
        source: Option<String>,
    },
    Unwatch {
        #[serde(default)]
        client: Option<String>,
        #[serde(default)]
        source: Option<String>,
    },
    Fullscreen {
        #[serde(default)]
        on: Option<bool>,
    },
    OpenSettings {
        #[serde(default)]
        tab: Option<String>,
    },
    CloseSettings,
    Keystroke {
        key: String,
    },
    Quit,
}

/// Messages arriving on the interface thread from background threads.
enum Wake {
    Core(ClientEvent),
    Layer(Attempted<VideoLayerHandle>),
    GlobalKey(KeyEvent),
    SupervisorGone,
    CoreExited,
}

struct ChannelCore {
    tx: UnboundedSender<ClientCommand>,
}

impl ClientCore for ChannelCore {
    fn send(&self, command: ClientCommand) {
        let _ = self.tx.send(command);
    }
}

/// Cache of decoded GPUI `RenderImage`s keyed by the avatar source string.
#[derive(Default)]
struct AvatarCache {
    decoded: HashMap<String, Option<Arc<RenderImage>>>,
    in_flight: HashSet<String>,
}

impl AvatarCache {
    fn get(&self, source: &str) -> Option<Arc<RenderImage>> {
        self.decoded.get(source).and_then(|opt| opt.clone())
    }

    fn clear(&mut self) {
        self.decoded.clear();
        self.in_flight.clear();
    }

    fn retain_live(&mut self, model: &ClientModel) {
        self.decoded
            .retain(|src, _| model.core.avatars.bytes_for_source(src).is_some());
        self.in_flight
            .retain(|src| model.core.avatars.bytes_for_source(src).is_some());
    }
}

/// Configuration passed when creating `ClientApp` inside the main GPUI window.
pub struct AppStart {
    pub cli: Cli,
    pub data_dir: PathBuf,
    pub state_file: Option<PathBuf>,
    pub pipe_token: Option<String>,
    pub pulse: Arc<WorkerPulse>,
    pub exit_code: Arc<AtomicU8>,
    pub handles: WindowHandles,
}

/// Central GPUI entity owning `ClientModel`, the core bridge, video layer lifecycle, and view
/// invalidation dispatch.
pub struct ClientApp {
    model: ClientModel,
    core: Option<Arc<dyn ClientCore>>,
    core_thread: Option<JoinHandle<()>>,
    layer: Option<VideoLayerHandle>,
    current_layer: CurrentLayer<VideoLayerHandle>,
    recovery: RecoveryDriver<VideoLayerHandle>,
    display_awake: DisplayAwake,
    avatars: AvatarCache,

    global_keys: Option<GlobalKeys>,
    focused_matcher: ComboMatcher,
    key_merger: KeySourceMerger,
    last_key_config: (KeySettings, StoredInputMode),
    last_capturing_key: Option<KeyAction>,
    force_keys_resync: bool,

    tile_ids: BTreeMap<TileKey, TileId>,
    next_tile_id: u64,
    bound_sinks: BTreeMap<TileKey, SinkId>,
    last_laid_out: Vec<TileKey>,
    last_picture_sizes: BTreeMap<TileKey, (u32, u32)>,

    data_dir: PathBuf,
    state_file: Option<PathBuf>,
    last_saved_call: Option<ClientActiveCall>,
    fallback_user: String,
    auto_join_channel: Option<String>,
    wake_timer_gen: u64,

    pulse: Arc<WorkerPulse>,
    exit_code: Arc<AtomicU8>,
    quitting: bool,
    shutdown_sent: bool,
    exit_ready: bool,
    restart_normal_requested: bool,
    last_page: Page,
    last_video_error: String,
}

impl ClientApp {
    pub fn start(start: AppStart, cx: &mut Context<Self>) -> Self {
        let now = Instant::now();
        let unix_ms = wall_now_ms();
        let mut model = ClientModel::new_at(now, unix_ms);

        let is_fixture = start.cli.fixture.is_some();
        let settings_path = start.data_dir.join("settings.json");
        let saved_settings = load_initial_settings(&settings_path);
        let force_software = saved_settings.video.software_only;

        let (wake_tx, wake_rx) = unbounded_channel();

        if start.cli.role == ProcessRole::Worker {
            let gone_tx = wake_tx.clone();
            parent::when_supervisor_goes(move || {
                let _ = gone_tx.send(Wake::SupervisorGone);
            });
        }

        // Open the native video layer unless running in safe mode, fixture mode, or final crash
        // notice mode. Failures never panic: the client opens with audio continuing.
        let mut initial_video_state = VideoState::Running;
        let layer = if is_fixture {
            None
        } else if start.cli.no_video {
            if start.cli.after_crashes.is_some() {
                initial_video_state = VideoState::Off {
                    reason: "Video disabled after repeated crashes".into(),
                };
            } else {
                initial_video_state = VideoState::SafeMode;
            }
            None
        } else {
            let cfg = VideoLayerConfig {
                adapter_override: saved_settings
                    .video
                    .decode_adapter
                    .clone()
                    .map(DecodeAdapter::Named),
                force_software,
                ..Default::default()
            };
            // SAFETY: `start.handles` belongs to GPUI's live window and `ClientApp` shuts the
            // layer down before the window closes.
            match unsafe { start.handles.open_layer(cfg) } {
                Ok(opened) => {
                    if force_software {
                        initial_video_state = VideoState::Software {
                            reason: "Software decoding enabled in settings".into(),
                        };
                    }
                    Some(opened)
                }
                Err(reason) => {
                    tracing::error!(%reason, "video layer failed to open at startup; continuing audio-only");
                    initial_video_state = VideoState::Off { reason };
                    None
                }
            }
        };

        let current_layer = CurrentLayer::new(layer.clone());

        let handles_for_recovery = start.handles;
        let adapter_for_recovery = saved_settings
            .video
            .decode_adapter
            .clone()
            .map(DecodeAdapter::Named);
        let layer_done_tx = wake_tx.clone();
        let recovery = RecoveryDriver::new(
            move |software| {
                let cfg = VideoLayerConfig {
                    adapter_override: adapter_for_recovery.clone(),
                    force_software: software || force_software,
                    ..Default::default()
                };
                // SAFETY: `ClientApp` stops `recovery` before allowing the window to close.
                unsafe { handles_for_recovery.open_layer(cfg) }
            },
            move |attempted| {
                let _ = layer_done_tx.send(Wake::Layer(attempted));
            },
        );

        let _ = model.host(HostChange::Video(initial_video_state), now);

        if let Some(fixture_name) = &start.cli.fixture {
            if let Err(err) = apply_fixture(&mut model, fixture_name, now, unix_ms) {
                tracing::error!(%err, "failed to load fixture");
            }
        } else {
            let rejoined_after_crash =
                start.cli.role == ProcessRole::Worker && start.cli.banner.is_some();
            if rejoined_after_crash || start.cli.after_crashes.is_some() {
                let _ = model.host(
                    HostChange::Start(StartHost {
                        rejoined_after_crash,
                        resuming_session: false,
                        after_crashes: start.cli.after_crashes.clone(),
                    }),
                    now,
                );
            }
            // Seed remembered server/user into settings slice before the core sends its own copy.
            let mut seeded = saved_settings.clone();
            if let Some(srv) = &start.cli.server {
                seeded.interface.server = srv.clone();
            }
            if let Some(user) = &start.cli.user {
                seeded.interface.user = user.clone();
            }
            let _ = model.event(ClientEvent::Settings(Arc::new(seeded)), now);
        }

        // Spawn `pylon-core` tokio runtime (2 worker threads, 8 MiB stack) when not in fixture
        // mode.
        let (core, core_thread): (Option<Arc<dyn ClientCore>>, Option<JoinHandle<()>>) =
            if is_fixture {
                (None, None)
            } else {
                start.pulse.active();
                let (cmd_tx, cmd_rx) = unbounded_channel();
                let video_output = layer
                    .is_some()
                    .then(|| video_output_builder(current_layer.clone(), output_on));
                let on_refresh_token: Option<RefreshTokenSink> =
                    (start.cli.role == ProcessRole::Worker).then(|| {
                        Arc::new(|tok: String| {
                            supervisor::emit_refresh_token_to_parent(&tok);
                        }) as RefreshTokenSink
                    });
                let audio_backend = if start.cli.test_hooks && !start.cli.os_audio {
                    AudioBackend::Test
                } else {
                    AudioBackend::Os
                };
                let config = ClientConfig {
                    settings_path,
                    device_name: default_device_name(),
                    video_output,
                    on_refresh_token,
                    audio_backend,
                    via: TestRoutes {
                        voice_via: start.cli.voice_via.clone(),
                        media_via: start.cli.media_via,
                        api_base: None,
                        ws_url: None,
                        test_sources: start.cli.test_hooks,
                    },
                };
                let core_wake_tx = wake_tx.clone();
                let core_exit_tx = wake_tx.clone();
                let core_pulse = Arc::clone(&start.pulse);
                let beat_pulse = Arc::clone(&start.pulse);
                let event_sink: pylon_call_api::EventSink = Arc::new(move |event| {
                    if matches!(event, ClientEvent::Heartbeat) {
                        beat_pulse.beat_session(unbiased_now_ms());
                    } else {
                        let _ = core_wake_tx.send(Wake::Core(event));
                    }
                });
                let thread = std::thread::Builder::new()
                    .name("pylon-core".into())
                    .stack_size(pylon_call_core::CALL_STACK)
                    .spawn(move || {
                        core_pulse.call_started(unbiased_now_ms());
                        let rt = tokio::runtime::Builder::new_multi_thread()
                            .worker_threads(2)
                            .thread_stack_size(pylon_call_core::CALL_STACK)
                            .enable_all()
                            .build()
                            .expect("tokio runtime");
                        rt.block_on(pylon_call_core::run_client(config, cmd_rx, event_sink));
                        let _ = core_exit_tx.send(Wake::CoreExited);
                    })
                    .expect("spawn pylon-core thread");
                (Some(Arc::new(ChannelCore { tx: cmd_tx })), Some(thread))
            };

        let fallback_user = start
            .cli
            .user
            .clone()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| saved_settings.interface.user.clone());
        let last_page = model.ui.page.clone();

        let initial_keys = model.core.settings.keys.clone();
        let initial_input_mode = model.core.settings.audio.input_mode;
        let mut focused_matcher = ComboMatcher::new();
        let _ = focused_matcher.set(&initial_keys, initial_input_mode);
        let mut key_merger = KeySourceMerger::new();
        let _ = key_merger.set_input_mode(initial_input_mode);

        let global_keys = if !is_fixture && !start.cli.already_running {
            let key_wake_tx = wake_tx.clone();
            let gk = GlobalKeys::start(
                APP_ID,
                ParentWindow::from_raw(start.handles.window),
                Arc::new(move |ev| {
                    let _ = key_wake_tx.send(Wake::GlobalKey(ev));
                }),
            );
            gk.set(&initial_keys, initial_input_mode);
            Some(gk)
        } else {
            None
        };

        let mut app = Self {
            model,
            core,
            core_thread,
            layer,
            current_layer,
            recovery,
            display_awake: DisplayAwake::new("Watching video in a Pylon call"),
            avatars: AvatarCache::default(),
            global_keys,
            focused_matcher,
            key_merger,
            last_key_config: (initial_keys, initial_input_mode),
            last_capturing_key: None,
            force_keys_resync: false,
            tile_ids: BTreeMap::new(),
            next_tile_id: 1,
            bound_sinks: BTreeMap::new(),
            last_laid_out: Vec::new(),
            last_picture_sizes: BTreeMap::new(),
            data_dir: start.data_dir,
            state_file: start.state_file,
            last_saved_call: None,
            fallback_user,
            auto_join_channel: start.cli.join_channel.clone(),
            wake_timer_gen: 0,
            pulse: start.pulse,
            exit_code: start.exit_code,
            quitting: false,
            shutdown_sent: false,
            exit_ready: is_fixture,
            restart_normal_requested: false,
            last_page,
            last_video_error: String::new(),
        };

        // Kick off session resume (crash restart) or CLI auto sign-in (`--join` + PYLON_PASSWORD).
        if !is_fixture && start.cli.after_crashes.is_none() {
            app.maybe_start_initial_session(&start.cli, &saved_settings, start.pipe_token);
        }

        app.sync_tiles_and_layer(cx);
        app.start_background_tasks(wake_rx, cx);
        app
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(model: ClientModel, _cx: &mut Context<Self>) -> Self {
        let initial_keys = model.core.settings.keys.clone();
        let initial_input_mode = model.core.settings.audio.input_mode;
        let mut focused_matcher = ComboMatcher::new();
        let _ = focused_matcher.set(&initial_keys, initial_input_mode);
        let mut key_merger = KeySourceMerger::new();
        let _ = key_merger.set_input_mode(initial_input_mode);
        let last_page = model.ui.page.clone();
        let last_capturing_key = model.ui.capturing_key;
        let current_layer = CurrentLayer::new(None);
        let recovery = RecoveryDriver::new(|_| Err("test".into()), |_| {});
        Self {
            model,
            core: None,
            core_thread: None,
            layer: None,
            current_layer,
            recovery,
            display_awake: DisplayAwake::new("test"),
            avatars: AvatarCache::default(),
            global_keys: None,
            focused_matcher,
            key_merger,
            last_key_config: (initial_keys, initial_input_mode),
            last_capturing_key,
            force_keys_resync: false,
            tile_ids: BTreeMap::new(),
            next_tile_id: 1,
            bound_sinks: BTreeMap::new(),
            last_laid_out: Vec::new(),
            last_picture_sizes: BTreeMap::new(),
            data_dir: PathBuf::new(),
            state_file: None,
            last_saved_call: None,
            fallback_user: String::new(),
            auto_join_channel: None,
            wake_timer_gen: 0,
            pulse: WorkerPulse::new(),
            exit_code: Arc::new(AtomicU8::new(0)),
            quitting: false,
            shutdown_sent: false,
            exit_ready: true,
            restart_normal_requested: false,
            last_page,
            last_video_error: String::new(),
        }
    }

    fn maybe_start_initial_session(
        &mut self,
        cli: &Cli,
        saved_settings: &NativeSettings,
        pipe_token: Option<String>,
    ) {
        let Some(core) = &self.core else {
            return;
        };
        let cli_server = cli.server.as_deref().filter(|s| !s.is_empty()).or_else(|| {
            let s = saved_settings.interface.server.as_str();
            (!s.is_empty()).then_some(s)
        });

        if let Some(token) = pipe_token {
            let fallback_channel = cli
                .join_channel
                .as_deref()
                .and_then(|c| c.parse::<u64>().ok())
                .map(ChannelId::from);
            let resolved = resolve_restart_call(
                self.state_file.as_deref(),
                cli_server,
                fallback_channel.as_ref(),
            );
            let (server, call) = match resolved {
                Some((Some(srv), call)) => (Some(srv), Some(call)),
                Some((None, call)) => (cli_server.map(str::to_owned), Some(call)),
                None => (cli_server.map(str::to_owned), None),
            };
            if let Some(server) = server.filter(|s| !s.is_empty()) {
                tracing::info!(%server, has_call = call.is_some(), "resuming session after worker restart");
                let start = StartHost {
                    resuming_session: true,
                    ..self.model.host.start.clone()
                };
                let _ = self.model.host(HostChange::Start(start), Instant::now());
                core.send(ClientCommand::ResumeSession {
                    server,
                    refresh_token: Secret::new(token),
                    call,
                });
                return;
            }
        }

        if let Ok(password) = std::env::var(pylon_call_core::args::PASSWORD_VAR)
            && !password.is_empty()
        {
            let server = cli_server.unwrap_or("").to_string();
            let user = cli
                .user
                .as_deref()
                .filter(|u| !u.is_empty())
                .unwrap_or(&saved_settings.interface.user)
                .to_string();
            if !server.is_empty() && !user.is_empty() {
                tracing::info!(%server, %user, "signing in from CLI credentials");
                core.send(ClientCommand::SignIn {
                    server,
                    user,
                    password: Secret::new(password),
                });
            }
        }
    }

    fn start_background_tasks(
        &mut self,
        mut wake_rx: UnboundedReceiver<Wake>,
        cx: &mut Context<Self>,
    ) {
        // 1. Drain core events and recovery completions (batching all ready items per wake).
        cx.spawn(async move |this, cx| {
            while let Some(first) = wake_rx.recv().await {
                let mut batch = vec![first];
                while let Ok(more) = wake_rx.try_recv() {
                    batch.push(more);
                }
                let ok = this.update(cx, |app, cx| app.process_wake_batch(batch, cx));
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        // 2. Periodic 1 s model tick (only notifies views when a visible number/expiry changes).
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MODEL_TICK_INTERVAL).await;
                let ok = this.update(cx, |app, cx| app.run_tick(cx));
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        // 3. Periodic 50 ms video layer poll (loss detection + `tile_content_size`).
        if self.core.is_some() {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(LAYER_CHECK_INTERVAL).await;
                    let ok = this.update(cx, |app, cx| app.poll_layer(cx));
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    // ── Public read-only accessors for views ─────────────────────────────────

    /// Public read-only accessors used by view modules.
    pub fn model(&self) -> &ClientModel {
        &self.model
    }

    pub fn layer(&self) -> Option<VideoLayerHandle> {
        self.layer.clone()
    }

    pub fn tile_id_for(&self, key: &TileKey) -> Option<TileId> {
        self.tile_ids.get(key).copied()
    }

    pub fn avatar_for_client(&self, client: &ClientId) -> Option<Arc<RenderImage>> {
        let source = self.model.core.avatars.source_for_client(client)?;
        self.avatars.get(source)
    }

    #[allow(dead_code)] // Exposed for view modules that look up avatars directly by source URL.
    pub fn avatar_for_source(&self, source: &str) -> Option<Arc<RenderImage>> {
        self.avatars.get(source)
    }

    #[allow(dead_code)] // Exposed for views distinguishing fixture mode from a live core.
    pub fn has_core(&self) -> bool {
        self.core.is_some()
    }

    #[allow(dead_code)] // Exposed for crash/log notices referencing the data directory.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    #[allow(dead_code)] // Exposed for crash/log notices referencing the log folder.
    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn is_leaving_to_quit(&self) -> bool {
        self.quitting
    }

    // ── Actions & Host updates ───────────────────────────────────────────────

    pub fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        if matches!(action, Action::RetryVideo) {
            self.trigger_retry_video(cx);
            return;
        }
        if matches!(action, Action::RetryKey(_)) {
            self.force_keys_resync = true;
        }
        let now = Instant::now();
        let outcome = self.model.act(action, now);
        self.finish_outcomes(outcome.changed, outcome.commands, outcome.wake_at, cx);
    }

    pub fn update_window_state(&mut self, window: WindowHost, cx: &mut Context<Self>) {
        if self.model.host.window == window {
            return;
        }
        let now = Instant::now();
        let lost_focus = self.model.host.window.focused && !window.focused;
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at = None;

        if lost_focus {
            let _ = self.focused_matcher.release_all();
            let releases = self.key_merger.on_focus_lost();
            self.apply_merged_key_events(releases, now, &mut changed, &mut commands, &mut wake_at);
        }

        let outcome = self.model.host(HostChange::Window(window), now);
        changed |= outcome.changed;
        commands.extend(outcome.commands);
        merge_wake(&mut wake_at, outcome.wake_at);
        self.finish_outcomes(changed, commands, wake_at, cx);
    }

    /// Processes a focused-window key press through `ComboMatcher` and `KeySourceMerger`.
    /// Returns `true` when the key matched a bound action.
    pub fn handle_focused_key_down(
        &mut self,
        key: KeyName,
        modifiers: KeyModifiers,
        is_held: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_focused_key_down_at(key, modifiers, is_held, Instant::now(), cx)
    }

    pub(crate) fn handle_focused_key_down_at(
        &mut self,
        key: KeyName,
        modifiers: KeyModifiers,
        is_held: bool,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let raw = self.focused_matcher.key_down(key, modifiers, is_held);
        if raw.is_empty() {
            return false;
        }
        let mut merged = Vec::new();
        for ev in raw {
            merged.extend(self.key_merger.on_event(KeySource::Focused, ev, now));
        }
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at = None;
        self.apply_merged_key_events(merged, now, &mut changed, &mut commands, &mut wake_at);
        self.finish_outcomes(changed, commands, wake_at, cx);
        true
    }

    /// Processes a focused-window key release through `ComboMatcher` and `KeySourceMerger`.
    pub fn handle_focused_key_up(&mut self, key: &KeyName, cx: &mut Context<Self>) -> bool {
        self.handle_focused_key_up_at(key, Instant::now(), cx)
    }

    pub(crate) fn handle_focused_key_up_at(
        &mut self,
        key: &KeyName,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> bool {
        let raw = self.focused_matcher.key_up(key);
        if raw.is_empty() {
            return false;
        }
        let mut merged = Vec::new();
        for ev in raw {
            merged.extend(self.key_merger.on_event(KeySource::Focused, ev, now));
        }
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at = None;
        self.apply_merged_key_events(merged, now, &mut changed, &mut commands, &mut wake_at);
        self.finish_outcomes(changed, commands, wake_at, cx);
        true
    }

    #[cfg(test)]
    pub(crate) fn inject_global_key_event_at(
        &mut self,
        event: KeyEvent,
        now: Instant,
        cx: &mut Context<Self>,
    ) {
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at = None;
        self.apply_global_key_event(event, now, &mut changed, &mut commands, &mut wake_at);
        self.finish_outcomes(changed, commands, wake_at, cx);
    }

    /// Applies a `--test-hooks` control command that targets `ClientModel`.
    pub fn handle_control_command(&mut self, cmd: ControlCommand, cx: &mut Context<Self>) {
        match cmd {
            ControlCommand::Mute { on } => {
                let action = match on {
                    Some(v) => Action::SetMuted(v),
                    None => Action::ToggleMute,
                };
                self.act(action, cx);
            }
            ControlCommand::Deafen { on } => {
                let action = match on {
                    Some(v) => Action::SetDeafened(v),
                    None => Action::ToggleDeafen,
                };
                self.act(action, cx);
            }
            ControlCommand::Join { channel } => {
                if let Some(id) = resolve_channel_target(&self.model, &channel) {
                    self.act(Action::JoinChannel(id), cx);
                } else {
                    tracing::warn!(%channel, "control command join: channel not found");
                }
            }
            ControlCommand::Leave => {
                self.act(Action::LeaveCall, cx);
            }
            ControlCommand::Watch { client, source } => {
                if let Some(tile) = self.resolve_control_tile(client.as_deref(), source.as_deref())
                {
                    self.act(Action::WatchTile { tile, on: true }, cx);
                } else {
                    tracing::warn!(?client, ?source, "control command watch: tile not found");
                }
            }
            ControlCommand::Unwatch { client, source } => {
                if let Some(tile) = self.resolve_control_tile(client.as_deref(), source.as_deref())
                {
                    self.act(Action::WatchTile { tile, on: false }, cx);
                } else {
                    tracing::warn!(?client, ?source, "control command unwatch: tile not found");
                }
            }
            ControlCommand::Fullscreen { on } => match on {
                Some(want) if want == self.model.wants_fullscreen() => {}
                _ => self.act(Action::ToggleFullscreen, cx),
            },
            ControlCommand::OpenSettings { tab } => {
                let target = match tab.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("video") => SettingsTab::Video,
                    Some("keys") => SettingsTab::Keys,
                    _ => SettingsTab::Audio,
                };
                self.act(Action::OpenSettings(target), cx);
            }
            ControlCommand::CloseSettings => {
                self.act(Action::CloseSettings, cx);
            }
            ControlCommand::Keystroke { .. } | ControlCommand::Quit => {}
        }
    }

    fn resolve_control_tile(
        &self,
        client_hint: Option<&str>,
        source_hint: Option<&str>,
    ) -> Option<TileKey> {
        let wanted_source = match source_hint.map(str::to_ascii_lowercase).as_deref() {
            Some("camera") => Some(VideoSource::Camera),
            Some("screen") => Some(VideoSource::Screen),
            _ => None,
        };
        let client_matches = |id: &ClientId| -> bool {
            let Some(hint) = client_hint else {
                return true;
            };
            if id.as_str() == hint {
                return true;
            }
            self.model
                .core
                .directory
                .clients
                .get(id)
                .is_some_and(|c| c.name.eq_ignore_ascii_case(hint))
        };
        let me = self.model.self_id();
        self.model
            .all_tiles()
            .into_iter()
            .find(|tile| {
                if client_hint.is_none() && me == Some(&tile.client) {
                    return false;
                }
                client_matches(&tile.client) && wanted_source.is_none_or(|s| s == tile.source)
            })
            .or_else(|| {
                let hint = client_hint?;
                let id = self
                    .model
                    .core
                    .directory
                    .clients
                    .iter()
                    .find(|(cid, info)| {
                        cid.as_str() == hint || info.name.eq_ignore_ascii_case(hint)
                    })
                    .map(|(cid, _)| cid.clone())
                    .or_else(|| hint.parse::<u64>().ok().map(ClientId::from))?;
                Some(TileKey {
                    client: id,
                    source: wanted_source.unwrap_or(VideoSource::Screen),
                })
            })
    }

    /// Produces a JSON telemetry snapshot of model, tiles, peers, and video layer state for
    /// `--stats-file`.
    pub fn live_stats_json(&self) -> Value {
        let now = Instant::now();
        let (account, me) = match &self.model.core.account {
            AccountState::SignedOut(_) => ("signed_out", None),
            AccountState::SigningIn => ("signing_in", None),
            AccountState::Online { me, .. } => ("online", Some(me.as_str().to_string())),
        };
        let page = match &self.model.ui.page {
            Page::SignIn => "sign_in".to_string(),
            Page::Stage => "stage".to_string(),
            Page::CallPage(ch) => format!("call_page:{}", ch.as_str()),
            Page::Settings => "settings".to_string(),
        };
        let phase = match &self.model.core.call.phase {
            CallPhase::None => "none",
            CallPhase::Joining { .. } => "joining",
            CallPhase::Connected { .. } => "connected",
            CallPhase::Switching { .. } => "switching",
            CallPhase::Reconnecting { .. } => "reconnecting",
            CallPhase::Leaving { .. } => "leaving",
        };
        let active_channel = self.model.active_channel().cloned();
        let active_channel_name = active_channel.as_ref().and_then(|ch| {
            self.model
                .core
                .directory
                .channels
                .iter()
                .find(|c| &c.id == ch)
                .map(|c| c.name.clone())
        });
        let video_state = match &self.model.host.video.state {
            VideoState::Running => "running",
            VideoState::Software { .. } => "software",
            VideoState::Restarting => "restarting",
            VideoState::Off { .. } => "off",
            VideoState::SafeMode => "safe_mode",
        };

        let tiles: Vec<Value> = self
            .model
            .stage_tiles(now)
            .into_iter()
            .map(|t| {
                let dims = self.model.host.video.sizes.get(&t.key).copied();
                json!({
                    "client": t.key.client.as_str(),
                    "source": match t.key.source {
                        VideoSource::Screen => "screen",
                        VideoSource::Camera => "camera",
                    },
                    "name": t.name,
                    "is_self": t.is_self,
                    "watched": t.watched,
                    "paused": t.paused,
                    "visual": format!("{:?}", t.visual),
                    "sink": t.sink.map(|s| s.0),
                    "width": dims.map(|(w, _)| w),
                    "height": dims.map(|(_, h)| h),
                    "codec": t.codec,
                })
            })
            .collect();

        let peers: Vec<Value> = active_channel
            .as_ref()
            .map(|ch| {
                self.model
                    .core
                    .directory
                    .voice
                    .iter()
                    .filter(|(_, info)| &info.channel == ch)
                    .map(|(cid, info)| {
                        let name = self
                            .model
                            .core
                            .directory
                            .clients
                            .get(cid)
                            .map(|c| c.name.clone())
                            .unwrap_or_default();
                        json!({
                            "id": cid.as_str(),
                            "name": name,
                            "muted": info.muted,
                            "deafened": info.deafened,
                            "gagged": info.gagged,
                            "server_deafened": info.server_deafened,
                            "connected": info.connected,
                            "speaking": self.model.is_client_speaking_in(cid, ch),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let layer_stats = self.layer.as_ref().map(|l| {
            let st = l.stats();
            json!({
                "frames_presented": st.frames_presented,
                "active_tier": format!("{:?}", st.active_tier),
                "adapter_name": st.adapter_name,
                "wl_buffer_imports": st.wl_buffer_imports,
                "wl_buffer_releases": st.wl_buffer_releases,
                "recovery_count": st.recovery_count,
                "last_error": st.last_error,
            })
        });

        json!({
            "pid": std::process::id(),
            "account": account,
            "me": me,
            "page": page,
            "phase": phase,
            "active_channel": active_channel.map(|c| c.as_str().to_string()),
            "active_channel_name": active_channel_name,
            "muted": self.model.core.call.muted,
            "deafened": self.model.core.call.deafened,
            "fullscreen": self.model.host.window.fullscreen,
            "rejoined_after_crash": self.model.host.start.rejoined_after_crash,
            "video_state": video_state,
            "layer": layer_stats,
            "tiles": tiles,
            "peers": peers,
        })
    }

    pub fn notify_system_wake(&mut self) {
        self.send_command(ClientCommand::SystemWake);
    }

    /// Safe-mode "Turn video on": exits with status 75 without sending `Shutdown` or deleting
    /// `client-active-call.json`, so the supervisor starts a fresh normal worker with video on.
    pub fn trigger_turn_video_on(&mut self, cx: &mut Context<Self>) {
        tracing::info!("safe-mode turn-video-on requested: exiting with restart status 75");
        self.restart_normal_requested = true;
        self.exit_ready = true;
        self.exit_code
            .store(RESTART_NORMAL_EXIT_CODE, Ordering::Release);
        self.shutdown_video_layer();
        cx.quit();
    }

    /// Retries opening the video layer after video degraded to `Off`.
    pub fn trigger_retry_video(&mut self, cx: &mut Context<Self>) {
        if self.core.is_none() || self.recovery.busy() {
            return;
        }
        let now = Instant::now();
        let old = self.layer.take();
        self.current_layer.set(None);
        self.bound_sinks.clear();
        self.last_picture_sizes.clear();
        let started = self
            .recovery
            .trigger(now, "user requested video retry", move || {
                if let Some(layer) = old {
                    layer.shutdown();
                }
            });
        if started.is_some() {
            let outcome = self
                .model
                .host(HostChange::Video(VideoState::Restarting), now);
            self.finish_outcomes(outcome.changed, outcome.commands, outcome.wake_at, cx);
        }
    }

    /// Starts graceful window-close teardown: displays "Leaving…", sends `Shutdown`, and quits
    /// once `ClientEvent::Ended` arrives or 9 s elapse. Returns `true` if the window may close
    /// immediately.
    pub fn begin_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.exit_ready {
            return true;
        }
        if self.quitting {
            return false;
        }
        self.quitting = true;
        self.pulse.ended("quit");
        if let Some(path) = self.state_file.clone() {
            self.last_saved_call = None;
            cx.background_executor()
                .spawn(async move {
                    ClientActiveCall::remove(&path);
                })
                .detach();
        }
        let now = Instant::now();
        let outcome = self.model.act(Action::Quit, now);
        self.shutdown_sent = true;
        self.finish_outcomes(
            outcome.changed | Changed::ALL,
            outcome.commands,
            outcome.wake_at,
            cx,
        );

        let deadline = Instant::now() + QUIT_WAIT_LIMIT;
        cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |app, cx| {
                        let core_done = app.model.core.ended
                            || app
                                .core_thread
                                .as_ref()
                                .is_none_or(JoinHandle::is_finished);
                        if core_done || Instant::now() >= deadline {
                            if !core_done {
                                tracing::warn!(
                                    "call core did not finish within {QUIT_WAIT_LIMIT:?}; quitting anyway"
                                );
                            }
                            app.shutdown_video_layer();
                            app.exit_ready = true;
                            cx.quit();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
                cx.background_executor().timer(QUIT_POLL_INTERVAL).await;
            }
        })
        .detach();
        false
    }

    /// Synchronous last-chance shutdown hook run from `App::on_app_quit` (covers Windows
    /// `WM_ENDSESSION`, where GPUI grants 200 ms without asking `on_window_should_close`).
    pub fn on_app_quit(&mut self) {
        if self.restart_normal_requested {
            self.shutdown_video_layer();
            return;
        }
        self.pulse.ended("app quit");
        if let Some(path) = &self.state_file {
            ClientActiveCall::remove(path);
        }
        if !self.shutdown_sent {
            self.shutdown_sent = true;
            self.send_command(ClientCommand::Shutdown);
        }
        let deadline = Instant::now() + APP_QUIT_WAIT_LIMIT;
        while !self.model.core.ended
            && self.core_thread.as_ref().is_some_and(|t| !t.is_finished())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.shutdown_video_layer();
    }

    // ── Internal event & timer processing ────────────────────────────────────

    fn process_wake_batch(&mut self, batch: Vec<Wake>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at: Option<Instant> = None;

        for wake in batch {
            match wake {
                Wake::Core(event) => {
                    if let ClientEvent::VideoOutputLost(ref reason) = event {
                        self.trigger_layer_recovery(reason, now, &mut changed, &mut commands);
                    }
                    let avatar_to_decode = match &event {
                        ClientEvent::Avatar {
                            source,
                            bytes: Some(bytes),
                            ..
                        } => Some((source.clone(), Arc::clone(bytes))),
                        _ => None,
                    };
                    let signed_out =
                        matches!(event, ClientEvent::Account(AccountState::SignedOut(_)));

                    let outcome = self.model.event(event, now);
                    changed |= outcome.changed;
                    commands.extend(outcome.commands);
                    merge_wake(&mut wake_at, outcome.wake_at);

                    if signed_out {
                        self.avatars.clear();
                    } else if let Some((source, bytes)) = avatar_to_decode {
                        self.schedule_avatar_decode(source, bytes, cx);
                    } else {
                        self.avatars.retain_live(&self.model);
                    }
                }
                Wake::Layer(attempted) => {
                    self.on_layer_attempted(
                        attempted,
                        now,
                        &mut changed,
                        &mut commands,
                        &mut wake_at,
                    );
                }
                Wake::GlobalKey(event) => {
                    self.apply_global_key_event(
                        event,
                        now,
                        &mut changed,
                        &mut commands,
                        &mut wake_at,
                    );
                }
                Wake::SupervisorGone => {
                    tracing::warn!("supervisor exited unexpectedly; leaving call and quitting");
                    let _ = self.begin_quit(cx);
                    return;
                }
                Wake::CoreExited => {
                    self.model.core.ended = true;
                }
            }
        }

        // If `--join <channel>` was requested, join once online and the directory has arrived.
        if let Some(target) = self.auto_join_channel.clone()
            && self.model.is_link_connected()
            && !self.model.core.directory.channels.is_empty()
            && let Some(channel_id) = resolve_channel_target(&self.model, &target)
        {
            self.auto_join_channel = None;
            let outcome = self.model.act(Action::JoinChannel(channel_id), now);
            changed |= outcome.changed;
            commands.extend(outcome.commands);
            merge_wake(&mut wake_at, outcome.wake_at);
        }

        self.finish_outcomes(changed, commands, wake_at, cx);
    }

    fn run_tick(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let outcome = self.model.tick(now, wall_now_ms());
        self.finish_outcomes(outcome.changed, outcome.commands, outcome.wake_at, cx);
    }

    fn poll_layer(&mut self, cx: &mut Context<Self>) {
        let Some(layer) = self.layer.clone() else {
            return;
        };
        let now = Instant::now();
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at = None;

        if let Some(reason) = layer.needs_recovery() {
            self.trigger_layer_recovery(&reason, now, &mut changed, &mut commands);
            self.finish_outcomes(changed, commands, wake_at, cx);
            return;
        }

        let laid_out = self.model.laid_out();
        for key in laid_out {
            let Some(&tile_id) = self.tile_ids.get(&key) else {
                continue;
            };
            if let Some(size) = layer.tile_content_size(tile_id)
                && size.0 > 0
                && size.1 > 0
                && self.last_picture_sizes.get(&key) != Some(&size)
            {
                self.last_picture_sizes.insert(key.clone(), size);
                let outcome = self.model.host(HostChange::PictureSize(key, size), now);
                changed |= outcome.changed;
                commands.extend(outcome.commands);
                merge_wake(&mut wake_at, outcome.wake_at);
            }
        }

        if !changed.is_empty() || !commands.is_empty() {
            self.finish_outcomes(changed, commands, wake_at, cx);
        }
    }

    fn trigger_layer_recovery(
        &mut self,
        reason: &str,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.recovery.busy() {
            return;
        }
        tracing::warn!(%reason, "video layer lost; triggering background recovery");
        self.last_video_error = reason.to_string();
        let old = self.layer.take();
        self.current_layer.set(None);
        self.bound_sinks.clear();
        self.last_picture_sizes.clear();
        let reopen = self.recovery.trigger(now, reason, move || {
            if let Some(layer) = old {
                layer.shutdown();
            }
        });
        let video_state = match reopen {
            Some(_) => VideoState::Restarting,
            None => VideoState::Off {
                reason: reason.to_string(),
            },
        };
        let outcome = self.model.host(HostChange::Video(video_state), now);
        *changed |= outcome.changed;
        commands.extend(outcome.commands);
    }

    fn on_layer_attempted(
        &mut self,
        attempted: Attempted<VideoLayerHandle>,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
        wake_at: &mut Option<Instant>,
    ) {
        match self.recovery.finished(now, attempted) {
            Recovered::Layer { layer, software } => {
                layer.record_recovered();
                self.layer = Some(layer.clone());
                self.bound_sinks.clear();
                self.last_picture_sizes.clear();
                let core = self.core.clone();
                use_for_call(&self.current_layer, layer, || {
                    if let Some(core) = core {
                        core.send(ClientCommand::RestartVideo);
                    }
                });
                let state = if software {
                    VideoState::Software {
                        reason: self.last_video_error.clone(),
                    }
                } else {
                    VideoState::Running
                };
                let o1 = self.model.host(HostChange::Video(state), now);
                *changed |= o1.changed;
                commands.extend(o1.commands);
                merge_wake(wake_at, o1.wake_at);

                let o2 = self.model.host(HostChange::NewLayer, now);
                *changed |= o2.changed;
                commands.extend(o2.commands);
                merge_wake(wake_at, o2.wake_at);
            }
            Recovered::Retrying(_reopen) => {
                let outcome = self
                    .model
                    .host(HostChange::Video(VideoState::Restarting), now);
                *changed |= outcome.changed;
                commands.extend(outcome.commands);
                merge_wake(wake_at, outcome.wake_at);
            }
            Recovered::Off(reason) => {
                self.last_video_error = reason.clone();
                let outcome = self
                    .model
                    .host(HostChange::Video(VideoState::Off { reason }), now);
                *changed |= outcome.changed;
                commands.extend(outcome.commands);
                merge_wake(wake_at, outcome.wake_at);
            }
        }
    }

    fn apply_global_key_event(
        &mut self,
        event: KeyEvent,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
        wake_at: &mut Option<Instant>,
    ) {
        match event {
            KeyEvent::Status(action, status) => {
                let outcome = self.model.host(HostChange::Key(action, status), now);
                *changed |= outcome.changed;
                commands.extend(outcome.commands);
                merge_wake(wake_at, outcome.wake_at);
            }
            KeyEvent::Captured(combo) => {
                let outcome = self.model.act(Action::KeyCaptured(combo), now);
                *changed |= outcome.changed;
                commands.extend(outcome.commands);
                merge_wake(wake_at, outcome.wake_at);
            }
            KeyEvent::Pressed(_) | KeyEvent::Released(_) => {
                let merged = self.key_merger.on_event(KeySource::Global, event, now);
                self.apply_merged_key_events(merged, now, changed, commands, wake_at);
            }
        }
    }

    fn apply_merged_key_events(
        &mut self,
        events: Vec<KeyEvent>,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
        wake_at: &mut Option<Instant>,
    ) {
        for ev in events {
            let action = match ev {
                KeyEvent::Pressed(action) => Action::KeyPressed {
                    action,
                    source: StateKeySource::Global,
                },
                KeyEvent::Released(action) => Action::KeyReleased {
                    action,
                    source: StateKeySource::Global,
                },
                KeyEvent::Captured(combo) => Action::KeyCaptured(combo),
                KeyEvent::Status(action, status) => {
                    let outcome = self.model.host(HostChange::Key(action, status), now);
                    *changed |= outcome.changed;
                    commands.extend(outcome.commands);
                    merge_wake(wake_at, outcome.wake_at);
                    continue;
                }
            };
            let outcome = self.model.act(action, now);
            *changed |= outcome.changed;
            commands.extend(outcome.commands);
            merge_wake(wake_at, outcome.wake_at);
        }
    }

    fn sync_key_bindings(
        &mut self,
        now: Instant,
        changed: &mut Changed,
        wake_at: &mut Option<Instant>,
    ) {
        let desired = (
            self.model.core.settings.keys.clone(),
            self.model.core.settings.audio.input_mode,
        );
        if self.force_keys_resync || desired != self.last_key_config {
            self.force_keys_resync = false;
            let (ref keys, input_mode) = desired;
            let mut released = Vec::new();
            let set_res = self.focused_matcher.set(keys, input_mode);
            for ev in set_res.released {
                released.extend(self.key_merger.on_event(KeySource::Focused, ev, now));
            }
            released.extend(self.key_merger.set_input_mode(input_mode));
            if let Some(gk) = &self.global_keys {
                gk.set(keys, input_mode);
            }
            self.last_key_config = desired;
            let mut extra_cmds = Vec::new();
            self.apply_merged_key_events(released, now, changed, &mut extra_cmds, wake_at);
            for cmd in extra_cmds {
                self.send_command(cmd);
            }
        }

        let capturing_now = self.model.ui.capturing_key;
        if capturing_now.is_some() != self.last_capturing_key.is_some()
            && let Some(gk) = &self.global_keys
        {
            gk.capture(capturing_now.is_some());
        }
        self.last_capturing_key = capturing_now;
    }

    fn finish_outcomes(
        &mut self,
        mut changed: Changed,
        commands: Vec<ClientCommand>,
        mut wake_at: Option<Instant>,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        for command in commands {
            self.send_command(command);
        }

        self.sync_key_bindings(now, &mut changed, &mut wake_at);

        let tiles_hidden = self.sync_tiles_and_layer(cx);
        if tiles_hidden {
            changed.insert(Changed::STAGE);
        }

        self.display_awake.set(self.model.keeps_display_awake());
        self.sync_call_file(cx);

        if let Some(deadline) = wake_at {
            self.schedule_wake_timer(deadline, cx);
        }

        let page_changed = self.model.ui.page != self.last_page;
        if page_changed {
            self.last_page = self.model.ui.page.clone();
            changed.insert(Changed::STAGE | Changed::BANNER);
        }

        if !changed.is_empty() {
            cx.emit(ModelChanged(changed));
        }
    }

    /// Reconciles `TileId` allocation, sink bindings, and `place(visible: false)` for tiles that
    /// left `ClientModel::laid_out()`. Returns `true` when any previously placed tile was hidden.
    fn sync_tiles_and_layer(&mut self, _cx: &mut Context<Self>) -> bool {
        let all_tiles = self.model.all_tiles();
        for key in &all_tiles {
            self.tile_ids.entry(key.clone()).or_insert_with(|| {
                let id = TileId(self.next_tile_id);
                self.next_tile_id += 1;
                id
            });
        }

        // Collect live tile -> sink pairs from remote video and own previews.
        let mut live_sinks: BTreeMap<TileKey, SinkId> = BTreeMap::new();
        for rv in &self.model.core.video {
            if let Some(sink) = rv.sink {
                live_sinks.insert(rv.tile.clone(), sink);
            }
        }
        if let Some(me) = self.model.self_id().cloned() {
            if let ShareState::Live {
                preview: Some(sink),
                ..
            } = &self.model.core.share
            {
                live_sinks.insert(
                    TileKey {
                        client: me.clone(),
                        source: VideoSource::Screen,
                    },
                    *sink,
                );
            }
            if let ShareState::Live {
                preview: Some(sink),
                ..
            } = &self.model.core.camera
            {
                live_sinks.insert(
                    TileKey {
                        client: me,
                        source: VideoSource::Camera,
                    },
                    *sink,
                );
            }
        }

        if let Some(layer) = &self.layer {
            // Unbind removed tiles or tiles whose sink disappeared.
            let stale_keys: Vec<TileKey> = self
                .bound_sinks
                .keys()
                .filter(|key| !live_sinks.contains_key(*key))
                .cloned()
                .collect();
            for key in stale_keys {
                self.bound_sinks.remove(&key);
                self.last_picture_sizes.remove(&key);
                if let Some(&tile_id) = self.tile_ids.get(&key) {
                    layer.unbind_tile(tile_id);
                }
            }

            // Bind new or replaced sinks to their permanent TileId.
            for (key, sink) in live_sinks {
                if self.bound_sinks.get(&key) != Some(&sink)
                    && let Some(&tile_id) = self.tile_ids.get(&key)
                {
                    layer.bind_sink(tile_id, sink);
                    self.bound_sinks.insert(key, sink);
                }
            }
        }

        // Explicitly hide any tile that left `laid_out()` since the previous update, and prime any
        // newly bound laid-out tile whose first picture size has not arrived yet so the video
        // layer accepts and reports its first frame instead of dropping it as unplaced while the
        // UI renders the loading placeholder above the opaque stage background.
        let now_laid_out = self.model.laid_out();
        let mut layer_touched = false;
        if let Some(layer) = &self.layer {
            for old_key in &self.last_laid_out {
                if !now_laid_out.contains(old_key)
                    && let Some(&tile_id) = self.tile_ids.get(old_key)
                {
                    layer.place(
                        tile_id,
                        TilePlacement {
                            rect: LogicalRect::default(),
                            scale: 1.0,
                            visible: false,
                            z_order: 0,
                            fit: ScaleFit::Contain,
                        },
                    );
                    layer_touched = true;
                }
            }
            for key in &now_laid_out {
                if self.bound_sinks.contains_key(key)
                    && !self.last_picture_sizes.contains_key(key)
                    && !self.model.host.video.sizes.contains_key(key)
                    && let Some(&tile_id) = self.tile_ids.get(key)
                {
                    layer.place(
                        tile_id,
                        TilePlacement {
                            rect: LogicalRect {
                                x: 0.0,
                                y: 0.0,
                                width: 2.0,
                                height: 2.0,
                            },
                            scale: 1.0,
                            visible: true,
                            z_order: -1,
                            fit: ScaleFit::Contain,
                        },
                    );
                    layer_touched = true;
                }
            }
        }
        self.last_laid_out = now_laid_out;
        layer_touched
    }

    fn sync_call_file(&mut self, cx: &mut Context<Self>) {
        if self.restart_normal_requested || self.quitting {
            return;
        }
        let Some(path) = self.state_file.clone() else {
            return;
        };
        let desired = self.desired_call_file();
        if desired == self.last_saved_call {
            return;
        }
        self.last_saved_call = desired.clone();
        cx.background_executor()
            .spawn(async move {
                match desired {
                    Some(state) => {
                        if let Err(err) = state.write_atomic(&path) {
                            tracing::warn!(%err, path = %path.display(), "failed to write active call file");
                        }
                    }
                    None => ClientActiveCall::remove(&path),
                }
            })
            .detach();
    }

    fn desired_call_file(&self) -> Option<ClientActiveCall> {
        let server = match &self.model.core.account {
            AccountState::Online { server, .. } => server.clone(),
            _ => return None,
        };
        let channel = match &self.model.core.call.phase {
            CallPhase::Connected { channel } | CallPhase::Reconnecting { channel } => {
                channel.clone()
            }
            _ => return None,
        };
        let user = if !self.model.core.settings.interface.user.is_empty() {
            self.model.core.settings.interface.user.clone()
        } else {
            self.fallback_user.clone()
        };
        let watched: Vec<TileKey> = self
            .model
            .watched_tiles()
            .into_iter()
            .filter(|t| self.model.self_id() != Some(&t.client))
            .collect();
        Some(ClientActiveCall {
            server,
            user,
            call: ResumeCall {
                channel,
                muted: self.model.core.call.muted,
                deafened: self.model.core.call.deafened,
                watched,
            },
        })
    }

    fn schedule_wake_timer(&mut self, deadline: Instant, cx: &mut Context<Self>) {
        self.wake_timer_gen = self.wake_timer_gen.wrapping_add(1);
        let generation = self.wake_timer_gen;
        let wait = deadline.saturating_duration_since(Instant::now());
        cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let _ = this.update(cx, |app, cx| {
                if app.wake_timer_gen == generation {
                    app.run_tick(cx);
                }
            });
        })
        .detach();
    }

    fn schedule_avatar_decode(&mut self, source: String, bytes: Arc<[u8]>, cx: &mut Context<Self>) {
        if self.avatars.decoded.contains_key(&source)
            || !self.avatars.in_flight.insert(source.clone())
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { decode_avatar_image(&bytes) })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.avatars.in_flight.remove(&source);
                if app.model.core.avatars.bytes_for_source(&source).is_some() {
                    app.avatars.decoded.insert(source, decoded);
                    cx.emit(ModelChanged(
                        Changed::SIDEBAR | Changed::STAGE | Changed::CALL_BAR | Changed::OVERLAY,
                    ));
                }
            });
        })
        .detach();
    }

    fn send_command(&self, command: ClientCommand) {
        if let Some(core) = &self.core {
            core.send(command);
        }
    }

    fn shutdown_video_layer(&mut self) {
        self.display_awake.set(false);
        self.current_layer.set(None);
        self.recovery.stop(GPU_OPEN_DEADLINE);
        if let Some(layer) = self.layer.take() {
            layer.shutdown();
        }
    }
}

fn merge_wake(slot: &mut Option<Instant>, next: Option<Instant>) {
    if let Some(t) = next {
        *slot = Some(match *slot {
            Some(cur) => cur.min(t),
            None => t,
        });
    }
}

fn resolve_channel_target(model: &ClientModel, target: &str) -> Option<ChannelId> {
    if let Some(ch) = model
        .core
        .directory
        .channels
        .iter()
        .find(|c| c.id.as_str() == target)
    {
        return Some(ch.id.clone());
    }
    model
        .core
        .directory
        .channels
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(target))
        .map(|c| c.id.clone())
}

fn load_initial_settings(path: &Path) -> NativeSettings {
    let Ok(bytes) = std::fs::read(path) else {
        return NativeSettings::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn default_device_name() -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "desktop".into());
    format!("Pylon Native ({host})")
}
