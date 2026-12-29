// Live state controller for `pylon-client`.
//
// Owns `ClientModel`, the background `pylon-core` channel, the active `VideoLayerHandle` and its
// `RecoveryDriver`, display wake inhibition, decoded avatar images, permanent `TileId` mappings,
// hidden-tile placement bookkeeping, active-call file persistence, and graceful quit/shutdown.
//
// What the model asks for beyond the call is carried out in the modules below, each its own
// `impl ClientApp`: chat commands, files and the desktop (`desk`, `keyring`, `stored`,
// `services`), pictures (`pictures`), waiting files' texts (`texts`), dialogs and the clipboard
// (`exchange`), files opened with other programs (`open_with`), the activity rooms (`activities`),
// the windows of activities and videos (`popouts`), and the harness's side of chat (`control`, `dump`).

mod activities;
mod control;
mod desk;
mod dump;
#[allow(dead_code)] // Called by the views that attach, save, copy and open links.
mod exchange;
mod keyring;
mod look;
mod migration;
mod open_with;
#[allow(dead_code)] // Called by the views that draw pictures.
mod pictures;
mod popouts;
#[cfg(test)]
pub(crate) use popouts::tests::close;
mod services;
mod stored;
mod system;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
mod texts;
mod updater;
pub(crate) mod web;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gpui::{AnyWindowHandle, App, Context, EventEmitter, RenderImage, Task};
use pylon_call_api::{
    AccountState, AppearanceSettings, CallPhase, ChannelId, ClientCommand, ClientCore, ClientEvent,
    ClientId, KeyAction, KeyEvent, KeyName, KeySettings, NativeSettings, ResumeCall, Secret,
    ShareState, SinkId, StoredInputMode, TileKey, VideoSource,
};
use pylon_call_core::{
    AudioBackend, ClientConfig, CustomVideoOutput, DecodeAdapter, ProgramFeed, ProgramSources,
    RefreshTokenSink, TestRoutes, VideoDevice, VideoOutputBuilder, client::VideoDeviceSource,
};
use pylon_chat_api::{ChatCore, ChatEvent, ChatEventSink, Epoch, FileParts};
use pylon_chat_core::{ChatConfig, chat_channel, run_chat};
use pylon_client_host::{
    awake::DisplayAwake,
    crash::{unbiased_now_ms, wall_now_ms},
    heartbeat::WorkerPulse,
    instance::Invite,
    layer_glue::{
        CurrentLayer, WindowHandles, output_on, use_for_call, video_device as layer_video_device,
        video_output_builder,
    },
    parent,
    program::APP_ID,
    recovery_driver::{Attempted, LayerShutdown, Recovered, RecoveryDriver},
    reduced_motion,
    supervisor::{self, RESTART_NORMAL_EXIT_CODE},
    tray::TrayEvent,
};
use pylon_client_state::{
    Action, ActivityAction, Changed, ClientModel, HostChange, KeySource as StateKeySource, Outcome,
    Page, ServerAction, SettingsTab, StartHost, TileVisualState, UpdaterAction, VideoState,
    WindowHost,
    activities::PopoutId,
    chat::{layout::PaneId, rows::RowsChange},
};
use pylon_global_keys::{
    ComboMatcher, GlobalKeys, KeySource, KeySourceMerger, Modifiers as KeyModifiers, ParentWindow,
};
use pylon_ui::{
    avatar::decode_avatar_image,
    motion::{self, MotionSwitches},
};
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
    fixture::{FixtureChat, FixtureCore, apply_fixture},
    pop_out::{PopOutState, open_pop_out_window},
    window_shell::Held,
};

use self::{
    activities::{ActivityRuntime, Heard, LEAVE_WAIT_LIMIT, TellActivities},
    desk::Desk,
    open_with::Openings,
    pictures::Pictures,
    popouts::PopoutWindows,
    services::{DesktopEvent, DesktopServices, NoServices, Services, TellDesktop},
    system::Clock,
    texts::WaitingTexts,
    updater::{UpdaterController, UpdaterWake},
    web::{WebRuntime, WebWake},
};

pub use self::control::ChatControl;
pub use self::control::{FeedScroll, ScrollTo};
pub(crate) use self::exchange::{Cutter, Uncut, data_url, picture_of_data_url};
pub use self::look::{
    SeeThroughChange, behind, look_of, needs_restart, set_see_through_change, theme_of,
};
#[allow(unused_imports)] // For the views that draw pictures.
pub use self::pictures::{PictureKey, PictureState, ShownPicture};
pub use self::texts::TextState;
#[cfg(test)]
pub(crate) use self::texts::start_of;

/// How often the video layer is polled for device loss and picture dimensions.
const LAYER_CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// Periodic 1 s model tick for visible timers and expiry checks.
const MODEL_TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Maximum wait for `ClientEvent::Ended` after `on_window_should_close` sends `Shutdown`.
const QUIT_WAIT_LIMIT: Duration = Duration::from_secs(9);

/// How long the call core may take to end when a new worker is to go on with its session: a token
/// it is just renewing is handed over by then, and the old one is not taken a second time.
const RESTART_WAIT_LIMIT: Duration = Duration::from_secs(3);

/// How long the way out may wait for drafts and tabs to be written.
const SAVE_WAIT_LIMIT: Duration = Duration::from_secs(1);

/// How often the system's clock settings are read again.
const CLOCK_READ_INTERVAL: Duration = Duration::from_secs(60);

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
    PopOut,
    DockBack,
    FocusPopOut,
    /// Changes the look, as the Appearance page does. What is left out is as a new client has it.
    Appearance(AppearanceSettings),
    Keystroke {
        key: String,
    },
    Quit,
    /// The chat's commands.
    #[serde(untagged)]
    Chat(ChatControl),
}

/// Messages arriving on the interface thread from background threads.
enum Wake {
    Core(ClientEvent),
    Chat(Epoch, Box<ChatEvent>),
    Activities(Epoch, Heard),
    Web(WebWake),
    Updater(UpdaterWake),
    Desktop(DesktopEvent),
    Layer(Attempted<VideoLayerHandle>),
    GlobalKey(KeyEvent),
    SupervisorGone,
    CoreExited,
}

fn startup_video_output<L: Clone + Send + 'static>(
    no_video: bool,
    current_layer: CurrentLayer<L>,
    output_of: impl Fn(L) -> CustomVideoOutput + Send + 'static,
) -> Option<VideoOutputBuilder> {
    (!no_video).then(|| video_output_builder(current_layer, output_of))
}

fn startup_video_device<L: Clone + Send + 'static>(
    no_video: bool,
    current_layer: CurrentLayer<L>,
    device_of: impl Fn(&L) -> VideoDevice + Send + Sync + 'static,
) -> Option<VideoDeviceSource> {
    (!no_video).then(|| {
        Arc::new(move || current_layer.get().map(|layer| device_of(&layer))) as VideoDeviceSource
    })
}

/// Finishes a recovery attempt, immediately shutting down an opened layer and skipping installation
/// when the client is quitting.
fn finish_layer_attempt<L: LayerShutdown + Send + 'static>(
    quitting: bool,
    recovery: &mut RecoveryDriver<L>,
    attempted: Attempted<L>,
    now: Instant,
) -> Option<Recovered<L>> {
    let recovered = recovery.finished(now, attempted);
    if quitting {
        if let Recovered::Layer { layer, .. } = recovered {
            layer.shutdown();
        }
        return None;
    }
    Some(recovered)
}

trait TileLayerOps {
    fn bind_sink(&self, tile: TileId, sink: SinkId);
    fn unbind_tile(&self, tile: TileId);
    fn place(&self, tile: TileId, placement: TilePlacement);
}

impl TileLayerOps for VideoLayerHandle {
    fn bind_sink(&self, tile: TileId, sink: SinkId) {
        VideoLayerHandle::bind_sink(self, tile, sink);
    }

    fn unbind_tile(&self, tile: TileId) {
        VideoLayerHandle::unbind_tile(self, tile);
    }

    fn place(&self, tile: TileId, placement: TilePlacement) {
        VideoLayerHandle::place(self, tile, placement);
    }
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
    pub window: AnyWindowHandle,
}

/// Central GPUI entity owning `ClientModel`, the core bridge, video layer lifecycle, and view
/// invalidation dispatch.
pub struct ClientApp {
    model: ClientModel,
    core: Option<Arc<dyn ClientCore>>,
    chat: Option<Arc<dyn ChatCore>>,
    /// Producer end for mixing chat media playback into the call's speaker callback.
    program_feed: Option<Arc<Mutex<ProgramFeed>>>,
    /// What outcomes asked for beyond calls and is still to be done.
    noted: Outcome,
    activities: ActivityRuntime,
    web: WebRuntime,
    desk: Desk,
    pictures: Pictures,
    waiting_texts: WaitingTexts,
    openings: Openings,
    clock: Clock,
    /// `None` in a fixture, whose core answers at once and has no video to give.
    core_thread: Option<JoinHandle<()>>,
    /// Main window's video layer, kept open with hidden tiles while the stage is popped out.
    main_layer: Option<VideoLayerHandle>,
    /// Pop-out window state while the stage is open in a separate window.
    pop_out: Option<PopOutState>,
    pop_out_opening: bool,
    /// The windows of activities and videos.
    popouts: PopoutWindows<Held>,
    /// The window in which it was last asked to end its activity.
    end_asked_in: Option<PopoutId>,
    layer_cfg_adapter: Option<DecodeAdapter>,
    layer_cfg_force_software: bool,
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
    last_visible_holes: BTreeSet<TileKey>,
    last_picture_sizes: BTreeMap<TileKey, (u32, u32)>,

    data_dir: PathBuf,
    migration: Option<pylon_client_host::migration::MigrationState>,
    updater: UpdaterController,
    state_file: Option<PathBuf>,
    last_saved_call: Option<ClientActiveCall>,
    fallback_user: String,
    auto_join_channel: Option<String>,
    /// Wakes the model when time alone changes something; a new one takes its place.
    wake_timer: Option<Task<()>>,

    pulse: Arc<WorkerPulse>,
    exit_code: Arc<AtomicU8>,
    quitting: bool,
    shutdown_sent: bool,
    exit_ready: bool,
    restart_normal_requested: bool,
    last_page: Page,
    last_video_error: String,
    /// Tells the supervisor that the user signed out, so that no worker after this one signs them in.
    tell_signed_out: Box<dyn Fn()>,
}

impl ClientApp {
    pub fn start(start: AppStart, cx: &mut Context<Self>) -> Self {
        let now = Instant::now();
        let unix_ms = wall_now_ms();
        let mut model = ClientModel::new_at(now, unix_ms);

        let is_fixture = start.cli.fixture.is_some();
        let settings_path = start.data_dir.join("settings.json");
        let saved_settings = load_settings(&settings_path);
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

        let layer_cfg_adapter = saved_settings
            .video
            .decode_adapter
            .clone()
            .map(DecodeAdapter::Named);
        let handles_for_recovery = start.handles;
        let adapter_for_recovery = layer_cfg_adapter.clone();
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

        // Before the first event: drafts, saved servers and tabs, and what the system says.
        let mut asked = if is_fixture {
            Outcome::default()
        } else {
            model.load(stored::read_stored(&start.data_dir), now)
        };
        let mut clock = Clock::of_system();
        asked.then(model.host(HostChange::AppVersion(system::version_label()), now));
        for change in clock.read() {
            asked.then(model.host(change, now));
        }

        let mut update_apply_error_banner = None;
        if let Some(fixture_name) = &start.cli.fixture {
            if let Err(err) = apply_fixture(&mut model, fixture_name, now, unix_ms) {
                tracing::error!(%err, "failed to load fixture");
            }
        } else {
            let banner_update_error = start
                .cli
                .banner
                .as_deref()
                .and_then(pylon_client_host::updater::parse_update_failed_banner)
                .map(str::to_owned);
            let rejoined_after_crash = start.cli.role == ProcessRole::Worker
                && start.cli.banner.is_some()
                && banner_update_error.is_none();
            update_apply_error_banner = banner_update_error;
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
        // mode. The chat core runs beside the call core on it, on the call core's session.
        let chat: Option<Arc<dyn ChatCore>>;
        let program_feed: Option<Arc<Mutex<ProgramFeed>>>;
        let program_sources: Option<ProgramSources>;
        let (core, core_thread): (Option<Arc<dyn ClientCore>>, Option<JoinHandle<()>>) =
            if is_fixture {
                let (made_up_core, made_up_chat) = fixture_cores(&model, unix_ms, &wake_tx);
                chat = Some(made_up_chat);
                program_feed = None;
                program_sources = None;
                (Some(made_up_core), None)
            } else {
                start.pulse.active();
                let (cmd_tx, cmd_rx) = unbounded_channel();
                let video_output =
                    startup_video_output(start.cli.no_video, current_layer.clone(), output_on);
                let video_device = startup_video_device(
                    start.cli.no_video,
                    current_layer.clone(),
                    |layer: &VideoLayerHandle| {
                        layer_video_device(layer.gpu_device().as_ref(), layer.adapter())
                    },
                );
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
                        api_base: start.cli.api_via.clone(),
                        ws_url: start.cli.events_via.clone(),
                        test_sources: start.cli.test_hooks,
                    },
                };
                let (chat_handle, chat_inbox) = chat_channel();
                let on_session_lifecycle = chat_handle.lifecycle_sink();
                chat = Some(Arc::new(chat_handle));
                let chat_config = ChatConfig {
                    device_name: default_device_name(),
                    api_base: start.cli.api_via.clone(),
                };
                let chat_wake_tx = wake_tx.clone();
                let chat_events: ChatEventSink = Arc::new(move |epoch, event| {
                    let _ = chat_wake_tx.send(Wake::Chat(epoch, Box::new(event)));
                });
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
                let (feed, program_tap) = pylon_call_core::program();
                program_sources = Some(program_tap.sources());
                program_feed = Some(Arc::new(Mutex::new(feed)));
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
                        rt.spawn(run_chat(chat_config, chat_inbox, chat_events));
                        rt.block_on(
                            pylon_call_core::client::run_client_with_video_device_and_program(
                                config,
                                system::version_label(),
                                on_session_lifecycle,
                                video_device,
                                Some(program_tap),
                                cmd_rx,
                                event_sink,
                            ),
                        );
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

        // A harness and a fixture leave the desktop alone: its requests are only written down.
        let apart = is_fixture || start.cli.test_hooks;
        let desktop_wake_tx = wake_tx.clone();
        let tell: TellDesktop = Arc::new(move |event| {
            let _ = desktop_wake_tx.send(Wake::Desktop(event));
        });
        let services: Box<dyn Services> = if apart {
            Box::new(NoServices)
        } else {
            Box::new(DesktopServices::start(&start.handles, &tell, cx))
        };
        // On Windows GPUI shows the notifications, and there is always a way to.
        if apart || cfg!(windows) {
            asked.then(model.host(HostChange::Notifications(true), now));
        }
        // A fixture can run beside the real client on the same folder.
        let opened = if is_fixture {
            "opened-in-fixture"
        } else {
            "opened"
        };
        let openings = Openings::in_folder(start.data_dir.join(opened));
        let mut desk = Desk::new(services, Some(start.window), saved_settings.window_bounds);
        if apart {
            desk = desk.logged();
            cx.set_global(exchange::PicturesOfOurOwn::default());
        }
        if !is_fixture {
            desk = desk.on_folder(&start.data_dir, &tell);
        }
        // A worker started again after a crash was asked for this before.
        if let Some(invite) = start
            .cli
            .invite
            .clone()
            .filter(|_| start.cli.banner.is_none())
        {
            let Invite { host, code } = invite;
            let open = Action::Servers(ServerAction::OpenInvite { host, code });
            asked.then(model.act(open, now));
        }

        let updater =
            UpdaterController::new(is_fixture, start.cli.test_hooks, Some(wake_tx.clone()));
        asked.then(model.host(
            HostChange::Updater(updater.initial_host(update_apply_error_banner)),
            now,
        ));

        let rooms_wake_tx = wake_tx.clone();
        let tell_rooms: TellActivities = Arc::new(move |epoch, heard| {
            let _ = rooms_wake_tx.send(Wake::Activities(epoch, heard));
        });

        let mut app = Self {
            model,
            core,
            chat,
            program_feed,
            noted: Outcome::default(),
            activities: ActivityRuntime::new(tell_rooms),
            web: WebRuntime::new(
                !is_fixture,
                start.data_dir.clone(),
                wake_tx.clone(),
                program_sources,
            ),
            desk,
            pictures: Pictures::default(),
            waiting_texts: WaitingTexts::default(),
            openings,
            clock,
            core_thread,
            main_layer: layer,
            pop_out: None,
            pop_out_opening: false,
            popouts: PopoutWindows::default(),
            end_asked_in: None,
            layer_cfg_adapter,
            layer_cfg_force_software: force_software,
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
            last_visible_holes: BTreeSet::new(),
            last_picture_sizes: BTreeMap::new(),
            data_dir: start.data_dir,
            migration: None,
            updater,
            state_file: start.state_file,
            last_saved_call: None,
            fallback_user,
            auto_join_channel: start.cli.join_channel.clone(),
            wake_timer: None,
            pulse: start.pulse,
            exit_code: start.exit_code,
            quitting: false,
            shutdown_sent: false,
            exit_ready: is_fixture,
            restart_normal_requested: false,
            last_page,
            last_video_error: String::new(),
            tell_signed_out: Box::new(supervisor::emit_signed_out_to_parent),
        };

        // Kick off session resume (crash restart) or CLI auto sign-in (`--join` + PYLON_PASSWORD).
        if !is_fixture && start.cli.after_crashes.is_none() {
            app.maybe_start_initial_session(&start.cli, &saved_settings, start.pipe_token, cx);
        }

        app.set_motion_switches(cx);
        app.follow_look(cx);
        app.sync_player_gain();
        app.read_reduced_motion(cx);
        app.sync_tiles_and_layer(cx);
        app.start_background_tasks(wake_rx, cx);
        app.finish_outcome(asked, cx);
        if start.cli.migration_eligible() {
            app.init_migration_handoff(start.cli.import_electron_from.as_deref(), cx);
        }
        app.init_updater(
            is_fixture,
            start.cli.already_running,
            start.cli.test_hooks,
            saved_settings.general.check_updates_on_launch
                && app.model.host.updater.apply_error_banner.is_none(),
            cx,
        );
        #[cfg(target_os = "windows")]
        {
            let enabled = pylon_client_host::windows_install::launch_on_startup_enabled();
            app.host(HostChange::LaunchOnStartup(Some(enabled)), cx);
        }
        if app.model.ui.popped_out {
            let entity = cx.entity();
            cx.defer(move |cx| {
                entity.update(cx, |app, cx| app.sync_pop_out_window(cx));
            });
        }
        if start.cli.fixture.as_deref() == Some("media-playing") {
            let view_app = crate::views::connection::ViewApp::live(cx.entity());
            let key = crate::views::media::MediaKey::new(
                129u64.into(),
                "/files/attachments/fixture/mast.mp4".to_owned(),
            );
            let media_entity = crate::views::media::player(cx);
            cx.defer(move |cx| {
                media_entity.update(cx, |player, cx| {
                    player.open_and_play(
                        &view_app,
                        key,
                        crate::views::media::MediaKind::Film,
                        "mast.mp4".to_owned(),
                        Some(7_585),
                        Some((380, 214)),
                        cx,
                    );
                });
            });
        }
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
            chat: None,
            program_feed: None,
            noted: Outcome::default(),
            activities: ActivityRuntime::new(Arc::new(|_, _| {})),
            web: WebRuntime::disabled(),
            desk: Desk::apart(),
            pictures: Pictures::default(),
            waiting_texts: WaitingTexts::default(),
            openings: Openings::default(),
            clock: Clock::of_system(),
            core_thread: None,
            main_layer: None,
            pop_out: None,
            pop_out_opening: false,
            popouts: PopoutWindows::default(),
            end_asked_in: None,
            layer_cfg_adapter: None,
            layer_cfg_force_software: false,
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
            last_visible_holes: BTreeSet::new(),
            last_picture_sizes: BTreeMap::new(),
            data_dir: PathBuf::new(),
            migration: None,
            updater: UpdaterController::disabled(),
            state_file: None,
            last_saved_call: None,
            fallback_user: String::new(),
            auto_join_channel: None,
            wake_timer: None,
            pulse: WorkerPulse::new(),
            exit_code: Arc::new(AtomicU8::new(0)),
            quitting: false,
            shutdown_sent: false,
            exit_ready: true,
            restart_normal_requested: false,
            last_page,
            last_video_error: String::new(),
            tell_signed_out: Box::new(|| {}),
        }
    }

    /// Whether `window` is the client's main window (as opposed to a pop-out window).
    pub(crate) fn is_main_window(&self, window: AnyWindowHandle) -> bool {
        self.desk.window == Some(window)
    }

    /// Gives the program its window, where what it decoded lands. The window's views are made with
    /// the program, so it cannot have it from the start.
    #[cfg(test)]
    pub(crate) fn give_window(&mut self, window: AnyWindowHandle) {
        self.desk.window = Some(window);
    }

    /// Hands what is asked of the chat core to a test.
    #[cfg(test)]
    pub(crate) fn chat_for_test(&mut self, chat: Arc<dyn ChatCore>) {
        self.chat = Some(chat);
    }

    /// Puts the fixtures' own server behind a model that a preset made.
    #[cfg(test)]
    pub(crate) fn serve_for_test(&mut self, unix_ms: u64, cx: &mut Context<Self>) {
        let (wake_tx, wake_rx) = unbounded_channel();
        let (core, chat) = fixture_cores(&self.model, unix_ms, &wake_tx);
        (self.core, self.chat) = (Some(core), Some(chat));
        self.start_background_tasks(wake_rx, cx);
    }

    /// The chat core said this in the first session.
    #[cfg(test)]
    pub(crate) fn hear_for_test(&mut self, event: ChatEvent, cx: &mut Context<Self>) {
        self.process_wake_batch(vec![Wake::Chat(1, Box::new(event))], cx);
    }

    /// The call core said this.
    #[cfg(test)]
    pub(crate) fn hear_core_for_test(&mut self, event: ClientEvent, cx: &mut Context<Self>) {
        self.process_wake_batch(vec![Wake::Core(event)], cx);
    }

    fn maybe_start_initial_session(
        &mut self,
        cli: &Cli,
        saved_settings: &NativeSettings,
        pipe_token: Option<String>,
        cx: &mut Context<Self>,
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
                // Through the model, which then knows whom we are signed in as.
                self.act(
                    Action::SignIn {
                        server,
                        user,
                        password: Secret::new(password),
                    },
                    cx,
                );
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

        // The system's clock settings, which the user can change while we run.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK_READ_INTERVAL).await;
                let ok = this.update(cx, |app, cx| app.read_clock(cx));
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        // 3. Periodic 50 ms video layer poll (loss detection + `tile_content_size`).
        if self.core_thread.is_some() {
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
        if let Some(pop_out) = &self.pop_out {
            pop_out.layer.clone()
        } else {
            self.main_layer.clone()
        }
    }

    #[cfg(test)]
    pub fn has_pop_out_window(&self) -> bool {
        self.pop_out.is_some()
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
        if matches!(action, Action::Activity(ActivityAction::AskEnd(_))) {
            self.end_asked_in = None;
        }
        if matches!(action, Action::RetryVideo) {
            self.trigger_retry_video(cx);
            return;
        }
        if matches!(action, Action::FocusPopOut) {
            self.focus_pop_out_window(cx);
            return;
        }
        if matches!(action, Action::PopOutStage) {
            self.pop_out_stage(cx);
            return;
        }
        if matches!(action, Action::DockStage) {
            self.dock_stage(cx);
            return;
        }
        if matches!(action, Action::RetryKey(_)) {
            self.force_keys_resync = true;
        }
        if matches!(action, Action::Updater(UpdaterAction::DownloadUpdate))
            && !self.updater.is_download_in_flight()
        {
            self.updater.download_from_launch_prompt =
                self.model.host.updater.launch_prompt_visible;
        }
        let now = Instant::now();
        let outcome = self.model.act(action, now);
        self.finish_outcome(outcome, cx);
    }

    /// Tells the model something about the program around it.
    pub fn host(&mut self, change: HostChange, cx: &mut Context<Self>) {
        let outcome = self.model.host(change, Instant::now());
        self.finish_outcome(outcome, cx);
    }

    /// What changed in a pane's list of a chat since this was last called for the two. Told once:
    /// whoever calls it applies it to its list. The rows are then in `model().rows(pane, channel)`.
    #[allow(dead_code)] // Called by the view that draws a chat.
    pub fn update_rows(&mut self, pane: PaneId, channel: &ChannelId) -> RowsChange {
        self.model.update_rows(pane, channel, Instant::now())
    }

    /// The user pressed a key or moved the pointer in our window: all there is to tell whether
    /// they are at the computer where the desktop does not say.
    pub fn input_seen(&mut self) {
        self.desk.input_seen();
    }

    pub fn update_window_state(&mut self, window: WindowHost, cx: &mut Context<Self>) {
        if self.model.host.window == window {
            return;
        }
        let now = Instant::now();
        let lost_focus = self.model.host.window.focused && !window.focused;
        if !self.model.host.window.focused && window.focused {
            self.read_reduced_motion(cx);
        }
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at = None;

        if lost_focus {
            let _ = self.focused_matcher.release_all();
            let releases = self.key_merger.on_focus_lost();
            self.apply_merged_key_events(releases, now, &mut changed, &mut commands, &mut wake_at);
        }

        let outcome = self.model.host(HostChange::Window(window), now);
        let outcome = self.noted(outcome);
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
            ControlCommand::PopOut => {
                self.act(Action::PopOutStage, cx);
            }
            ControlCommand::DockBack => {
                self.act(Action::DockStage, cx);
            }
            ControlCommand::FocusPopOut => {
                self.act(Action::FocusPopOut, cx);
            }
            ControlCommand::Appearance(look) => self.act(Action::SetAppearance(look), cx),
            ControlCommand::Chat(command) => self.handle_chat_control(command, cx),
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

        let layer_stats = self.layer().map(|l| {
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

        let mut stats = json!({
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
            "popped_out": self.model.ui.popped_out,
            "pop_out_window_open": self.pop_out.is_some(),
            "popout_windows": self.popouts.open(),
            "rejoined_after_crash": self.model.host.start.rejoined_after_crash,
            "video_state": video_state,
            "layer": layer_stats,
            "tiles": tiles,
            "peers": peers,
        });
        // Only where a harness reads it: it holds what people wrote.
        if let (Some(_), Some(stats)) = (&self.desk.log, stats.as_object_mut()) {
            stats.insert("chat".into(), self.chat_dump(now));
        }
        stats
    }

    pub fn notify_system_wake(&mut self, cx: &mut Context<Self>) {
        self.send_command(ClientCommand::SystemWake);
        // Whatever fell due while the system slept.
        self.read_clock(cx);
        self.run_tick(cx);
    }

    fn read_clock(&mut self, cx: &mut Context<Self>) {
        for change in self.clock.read() {
            self.host(change, cx);
        }
    }

    /// Safe-mode "Turn video on": exits with status 75 and keeps `client-active-call.json`, so the
    /// supervisor starts a fresh normal worker with video on, which rejoins the call.
    /// `on_app_quit` ends the call core on the way.
    pub fn trigger_turn_video_on(&mut self, cx: &mut Context<Self>) {
        tracing::info!("safe-mode turn-video-on requested");
        self.trigger_restart(cx);
    }

    /// The program starts again, in a new window with video on, signed in and in its call as before.
    pub fn trigger_restart(&mut self, cx: &mut Context<Self>) {
        tracing::info!("exiting with restart status 75");
        self.restart_normal_requested = true;
        self.exit_ready = true;
        self.exit_code
            .store(RESTART_NORMAL_EXIT_CODE, Ordering::Release);
        self.shutdown_video_layer();
        cx.quit();
    }

    /// Retries opening the video layer after video degraded to `Off`.
    pub fn trigger_retry_video(&mut self, cx: &mut Context<Self>) {
        // A fixture has no thread of a core and no video layer either: none is opened for it.
        if self.core_thread.is_none() || self.recovery.busy() {
            return;
        }
        if self.pop_out.is_some() || self.model.ui.popped_out {
            self.dock_stage_inner(cx);
        }
        let now = Instant::now();
        let old = self.main_layer.take();
        self.current_layer.set(None);
        self.bound_sinks.clear();
        self.last_picture_sizes.clear();
        self.last_visible_holes.clear();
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
            self.finish_outcome(outcome, cx);
        }
    }

    /// Starts graceful window-close teardown: displays "Leaving…", sends `Shutdown`, and quits
    /// once `ClientEvent::Ended` arrives or 9 s elapse. Returns `true` if the window may close
    /// immediately.
    pub fn begin_quit(&mut self, cx: &mut Context<Self>) -> bool {
        self.begin_quit_internal(cx, true)
    }

    pub(super) fn begin_quit_internal(
        &mut self,
        cx: &mut Context<Self>,
        allow_install_on_quit: bool,
    ) -> bool {
        if self.exit_ready {
            if allow_install_on_quit {
                self.maybe_stage_install_on_quit();
            } else {
                self.updater.cancel_download();
            }
            self.close_pop_out_for_quit(cx);
            self.close_popouts_for_quit(cx);
            return true;
        }
        if self.quitting {
            return false;
        }
        if allow_install_on_quit {
            self.maybe_stage_install_on_quit();
        } else {
            self.updater.cancel_download();
        }
        self.save_window_place(cx);
        self.quitting = true;
        self.close_pop_out_for_quit(cx);
        self.close_popouts_for_quit(cx);
        self.recovery.close();
        self.pulse.ended("quit");
        self.keep_call(None);
        let now = Instant::now();
        let outcome = self.model.act(Action::Quit, now);
        let outcome = self.noted(outcome);
        self.shutdown_sent = true;
        self.finish_outcomes(
            outcome.changed | Changed::ALL,
            outcome.commands,
            outcome.wake_at,
            cx,
        );
        self.desk.leave();
        self.activities.end();

        let deadline = Instant::now() + QUIT_WAIT_LIMIT;
        let leave_deadline = Instant::now() + LEAVE_WAIT_LIMIT;
        cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |app, cx| {
                        let core_done = app.model.core.ended
                            || app
                                .core_thread
                                .as_ref()
                                .is_none_or(JoinHandle::is_finished);
                        let late = Instant::now() >= deadline;
                        let rooms_left =
                            app.activities.has_left() || Instant::now() >= leave_deadline;
                        if (core_done && app.desk.has_left() && rooms_left) || late {
                            app.desk.save_all(SAVE_WAIT_LIMIT);
                            if !core_done {
                                tracing::warn!(
                                    "call core did not finish within {QUIT_WAIT_LIMIT:?}; quitting anyway"
                                );
                            }
                            app.shutdown_video_layer();
                            app.web.shutdown();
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
        self.updater.cancel_download();
        // After a closed window the rooms had their time.
        let leaving_rooms = !self.quitting;
        if leaving_rooms {
            // Nobody closed the window first: the drafts and tabs that wait are saved now.
            let outcome = self.model.act(Action::Quit, Instant::now());
            self.save(outcome.files);
            // All that is asked for the rooms is that each is left.
            self.activities.end();
        }
        if self.restart_normal_requested {
            self.desk.save_all(APP_QUIT_WAIT_LIMIT);
            self.send_command(ClientCommand::Shutdown);
            let deadline = Instant::now() + RESTART_WAIT_LIMIT;
            let leave_deadline = Instant::now() + LEAVE_WAIT_LIMIT;
            while (self.core_thread.as_ref().is_some_and(|t| !t.is_finished())
                && Instant::now() < deadline)
                || (leaving_rooms && !self.activities.has_left() && Instant::now() < leave_deadline)
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.shutdown_video_layer();
            self.web.shutdown();
            self.openings.empty();
            return;
        }
        self.pulse.ended("app quit");
        self.keep_call(None);
        if !self.shutdown_sent {
            self.shutdown_sent = true;
            self.send_command(ClientCommand::Shutdown);
        }
        let deadline = Instant::now() + APP_QUIT_WAIT_LIMIT;
        self.desk.leave();
        // Flush pending local drafts and tab state before waiting on network or core teardown,
        // so slow remote shutdown cannot starve local disk writes.
        self.desk.save_all(APP_QUIT_WAIT_LIMIT);
        while (!self.desk.has_left()
            || (!self.model.core.ended
                && self.core_thread.as_ref().is_some_and(|t| !t.is_finished())))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        // They are being left meanwhile. After the saving, which they are not to take time from.
        while leaving_rooms && !self.activities.has_left() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.shutdown_video_layer();
        self.web.shutdown();
        // Last, when nothing is written into it any more.
        self.openings.empty();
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
                        if self.pop_out.is_some() {
                            tracing::warn!(
                                %reason,
                                "video output lost while popped out; returning stage to main window"
                            );
                            self.dock_stage_inner(cx);
                        } else {
                            self.trigger_layer_recovery(reason, now, &mut changed, &mut commands);
                        }
                    }
                    let is_avatar_event = matches!(event, ClientEvent::Avatar { .. });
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
                    if self.ends_a_session(&event) {
                        (self.tell_signed_out)();
                    }

                    let outcome = self.model.event(event, now);
                    let outcome = self.noted(outcome);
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
                    if is_avatar_event {
                        self.sync_web_avatars();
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
                Wake::Chat(epoch, event) => {
                    let outcome = self.hear_chat(epoch, *event, now, cx);
                    changed |= outcome.changed;
                    commands.extend(outcome.commands);
                    merge_wake(&mut wake_at, outcome.wake_at);
                }
                Wake::Activities(epoch, heard) => {
                    let outcome = self.hear_activities(epoch, heard, now);
                    changed |= outcome.changed;
                    commands.extend(outcome.commands);
                    merge_wake(&mut wake_at, outcome.wake_at);
                }
                Wake::Web(web_wake) => {
                    self.handle_web_wake(web_wake, cx);
                }
                Wake::Updater(updater_wake) => {
                    self.handle_updater_wake(updater_wake, cx);
                }
                Wake::Desktop(DesktopEvent::Tray(TrayEvent::Quit)) => {
                    if self.begin_quit(cx) {
                        cx.quit();
                    }
                }
                Wake::Desktop(event) => {
                    if let Some(outcome) = self.heard_from_desktop(event, now) {
                        let outcome = self.noted(outcome);
                        changed |= outcome.changed;
                        commands.extend(outcome.commands);
                        merge_wake(&mut wake_at, outcome.wake_at);
                    }
                }
                Wake::SupervisorGone => {
                    tracing::warn!("supervisor exited unexpectedly; leaving call and quitting");
                    let _ = self.begin_quit_internal(cx, false);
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
            let outcome = self.noted(outcome);
            changed |= outcome.changed;
            commands.extend(outcome.commands);
            merge_wake(&mut wake_at, outcome.wake_at);
        }

        self.finish_outcomes(changed, commands, wake_at, cx);
    }

    fn hear_chat(
        &mut self,
        epoch: Epoch,
        event: ChatEvent,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> Outcome {
        if self.handle_web_export_chat_event(epoch, &event) {
            return Outcome::default();
        }
        let over = matches!(
            event,
            ChatEvent::SessionOpened { .. } | ChatEvent::SessionClosed
        );
        let lost = self.pictures_lost_by(&event);
        let fetched = match &event {
            ChatEvent::AttachmentBytes { url, .. } => Some(url.clone()),
            _ => None,
        };
        let outcome = self.model.chat_event(epoch, event, now);
        if over {
            self.forget_all_pictures(cx);
            if let Some(entity) = crate::views::media::try_player(cx) {
                entity.update(cx, |player, cx| player.stop(cx));
            }
        }
        for key in lost {
            self.forget_picture(&key, cx);
        }
        if let Some(url) = fetched {
            self.picture_bytes_came(&url, cx);
        }
        self.noted(outcome)
    }

    fn run_tick(&mut self, cx: &mut Context<Self>) {
        self.web.sync_output_delay();
        let now = Instant::now();
        let outcome = self.model.tick(now, wall_now_ms());
        self.finish_outcome(outcome, cx);
    }

    fn poll_layer(&mut self, cx: &mut Context<Self>) {
        let Some(layer) = self.layer() else {
            return;
        };
        let now = Instant::now();
        let mut changed = Changed::EMPTY;
        let mut commands = Vec::new();
        let mut wake_at = None;

        if let Some(reason) = layer.needs_recovery() {
            if self.pop_out.is_some() {
                tracing::warn!(
                    %reason,
                    "pop-out video layer lost; returning stage to main window"
                );
                self.dock_stage(cx);
                return;
            }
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
                let outcome = self.noted(outcome);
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
        let old = self.main_layer.take();
        self.current_layer.set(None);
        self.bound_sinks.clear();
        self.last_picture_sizes.clear();
        self.last_visible_holes.clear();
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
        let outcome = self.noted(outcome);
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
        let Some(recovered) =
            finish_layer_attempt(self.quitting, &mut self.recovery, attempted, now)
        else {
            return;
        };
        match recovered {
            Recovered::Layer { layer, software } => {
                layer.record_recovered();
                self.main_layer = Some(layer.clone());
                self.bound_sinks.clear();
                self.last_picture_sizes.clear();
                self.last_visible_holes.clear();
                if self.pop_out.is_none() {
                    let core = self.core.clone();
                    use_for_call(&self.current_layer, layer, || {
                        if let Some(core) = core {
                            core.send(ClientCommand::RestartVideo);
                        }
                    });
                }
                let state = if software {
                    VideoState::Software {
                        reason: self.last_video_error.clone(),
                    }
                } else {
                    VideoState::Running
                };
                let o1 = self.model.host(HostChange::Video(state), now);
                let o1 = self.noted(o1);
                *changed |= o1.changed;
                commands.extend(o1.commands);
                merge_wake(wake_at, o1.wake_at);

                let o2 = self.model.host(HostChange::NewLayer, now);
                let o2 = self.noted(o2);
                *changed |= o2.changed;
                commands.extend(o2.commands);
                merge_wake(wake_at, o2.wake_at);
            }
            Recovered::Retrying(_reopen) => {
                let outcome = self
                    .model
                    .host(HostChange::Video(VideoState::Restarting), now);
                let outcome = self.noted(outcome);
                *changed |= outcome.changed;
                commands.extend(outcome.commands);
                merge_wake(wake_at, outcome.wake_at);
            }
            Recovered::Off(reason) => {
                self.last_video_error = reason.clone();
                let outcome = self
                    .model
                    .host(HostChange::Video(VideoState::Off { reason }), now);
                let outcome = self.noted(outcome);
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
                let outcome = self.noted(outcome);
                *changed |= outcome.changed;
                commands.extend(outcome.commands);
                merge_wake(wake_at, outcome.wake_at);
            }
            KeyEvent::Captured(combo) => {
                let outcome = self.model.act(Action::KeyCaptured(combo), now);
                let outcome = self.noted(outcome);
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
                    let outcome = self.noted(outcome);
                    *changed |= outcome.changed;
                    commands.extend(outcome.commands);
                    merge_wake(wake_at, outcome.wake_at);
                    continue;
                }
            };
            let outcome = self.model.act(action, now);
            let outcome = self.noted(outcome);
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

    /// Carries out all of one outcome.
    fn finish_outcome(&mut self, outcome: Outcome, cx: &mut Context<Self>) {
        let outcome = self.noted(outcome);
        self.finish_outcomes(outcome.changed, outcome.commands, outcome.wake_at, cx);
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
        self.carry_out_noted(&mut changed, &mut wake_at, cx);
        if changed.intersects(Changed::COMPOSER) {
            self.follow_waiting_pictures(cx);
            self.follow_waiting_texts();
        }
        self.open_what_arrived(cx);

        let tiles_hidden = self.sync_tiles_and_layer(cx);
        if tiles_hidden {
            changed.insert(Changed::STAGE);
        }

        self.display_awake.set(self.model.keeps_display_awake());
        if let Some(services) = &mut self.desk.services {
            services.set_system_awake(self.model.keeps_system_awake());
        }
        self.sync_call_file();

        if let Some(deadline) = wake_at {
            self.schedule_wake_timer(deadline, cx);
        }

        let page_changed = self.model.ui.page != self.last_page;
        if page_changed {
            self.last_page = self.model.ui.page.clone();
            changed.insert(Changed::STAGE | Changed::BANNER);
        }

        // Only what the start has set: a view under test decides for itself whether things move.
        if changed.intersects(Changed::SETTINGS) && motion::motion_switches(cx).is_some() {
            self.set_motion_switches(cx);
        }
        if changed.intersects(Changed::SETTINGS) {
            self.follow_look(cx);
            self.sync_player_gain();
            self.web.sync_output_delay();
        }
        if changed.intersects(Changed::SIGN_IN | Changed::TABS | Changed::ROSTER | Changed::SIDEBAR)
        {
            self.check_media_active(cx);
        }
        if changed
            .intersects(Changed::ACTIVITIES | Changed::TABS | Changed::SIGN_IN | Changed::ROSTER)
        {
            self.reconcile_web_surfaces(changed, cx);
        }
        self.sync_pop_out_window(cx);
        self.sync_popout_windows(cx);
        if !changed.is_empty() {
            cx.emit(ModelChanged(changed));
        }
    }

    pub(crate) fn program_feed(&self) -> Option<Arc<Mutex<ProgramFeed>>> {
        self.program_feed.clone()
    }

    #[cfg_attr(not(feature = "files"), allow(dead_code))]
    pub(crate) fn open_file_parts(&self, url: String) -> Arc<dyn FileParts> {
        struct Unreadable;
        impl FileParts for Unreadable {
            fn read_at(&self, _at: u64, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
            }

            fn len(&self) -> std::io::Result<u64> {
                Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
            }

            fn close(&self) {}
        }

        let (Some(chat), Some(epoch)) = (self.chat.clone(), self.model.chat.messages.epoch())
        else {
            return Arc::new(Unreadable);
        };
        chat.open_file(epoch, url)
    }

    fn sync_player_gain(&self) {
        if let Some(feed) = &self.program_feed {
            let p = &self.model.core.settings.player;
            let gain = if p.muted {
                0.0
            } else {
                (p.volume.min(100) as f32) / 100.0
            };
            if let Ok(feed) = feed.lock() {
                feed.set_gain(gain);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn check_media_active_for_test(&self, cx: &mut App) {
        self.check_media_active(cx);
    }

    fn check_media_active(&self, cx: &mut App) {
        let should_stop = {
            let Some(entity) = crate::views::media::try_player(cx) else {
                return;
            };
            let Some(active) = entity.read(cx).active_key().cloned() else {
                return;
            };
            let disconnected =
                self.model.server_host().is_none() || self.model.chat.messages.epoch().is_none();
            let channel_gone = !self
                .model
                .core
                .directory
                .channels
                .iter()
                .any(|c| c.id == active.channel)
                || !self.model.sees(&active.channel);
            disconnected || channel_gone
        };
        if should_stop && let Some(entity) = crate::views::media::try_player(cx) {
            entity.update(cx, |player, cx| player.stop(cx));
        }
    }

    /// Has the settings say what moves. What the system wishes stays as it was said last.
    fn set_motion_switches(&self, cx: &mut App) {
        let motion = &self.model.core.settings.motion;
        let before = motion::motion_switches(cx);
        let switches = MotionSwitches {
            enabled: motion.enabled,
            switch_views: motion.switch_views,
            user_join: motion.user_join,
            channel_list: motion.channel_list,
            new_messages: motion.new_messages,
            overlays: motion.overlays,
            stream_focus: motion.stream_focus,
            tabs: motion.tabs,
            call_bar: motion.call_bar,
            system_reduces: before.is_some_and(|before| before.system_reduces),
        };
        if before != Some(switches) {
            motion::set_motion(switches, cx);
        }
    }

    /// Asks the system whether things are to move less, and tells the switches once it answers. A
    /// fixture looks the same on every desktop, and a view under test sets its own switches.
    fn read_reduced_motion(&self, cx: &mut Context<Self>) {
        if self.exit_ready || motion::motion_switches(cx).is_none() {
            return;
        }
        let asked = cx
            .background_executor()
            .spawn(async { reduced_motion::reduced_motion() });
        cx.spawn(async move |_, cx| {
            let system_reduces = asked.await;
            cx.update(|cx| {
                let before = motion::motion_switches(cx);
                if let Some(before) = before.filter(|it| it.system_reduces != system_reduces) {
                    let switches = MotionSwitches {
                        system_reduces,
                        ..before
                    };
                    motion::set_motion(switches, cx);
                    cx.refresh_windows();
                }
            });
        })
        .detach();
    }

    /// Reconciles `TileId` allocation, sink bindings, and `place(visible: false)` for tiles that
    /// left `ClientModel::laid_out()`. Returns `true` when any previously placed tile was hidden.
    fn sync_tiles_and_layer(&mut self, _cx: &mut Context<Self>) -> bool {
        let layer = self.layer();
        self.sync_tiles_with(layer.as_ref().map(|l| l as &dyn TileLayerOps))
    }

    fn sync_tiles_with(&mut self, layer: Option<&dyn TileLayerOps>) -> bool {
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

        if let Some(layer) = layer {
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

        // Hide any tile that left `laid_out()` or stopped mounting a video hole while its sink
        // stays bound (for example, hiding self-preview leaves the tile unwatched in the strip).
        // Prime any newly bound watched laid-out tile whose first picture size has not arrived
        // yet so the video layer accepts and reports its first frame instead of dropping it as
        // unplaced while the UI renders the loading placeholder above the opaque stage background.
        let now_laid_out = self.model.laid_out();
        let now_watched = self.model.watched_tiles();
        let now_visible_holes: BTreeSet<TileKey> = self
            .model
            .stage_tiles(Instant::now())
            .into_iter()
            .filter(|tile| {
                now_laid_out.contains(&tile.key)
                    && matches!(
                        tile.visual,
                        TileVisualState::Playing | TileVisualState::Paused
                    )
            })
            .map(|tile| tile.key)
            .collect();
        let mut layer_touched = false;
        if let Some(layer) = layer {
            let mut to_hide: BTreeSet<TileKey> = BTreeSet::new();
            for old_key in &self.last_laid_out {
                if !now_laid_out.contains(old_key) {
                    to_hide.insert(old_key.clone());
                }
            }
            for old_key in &self.last_visible_holes {
                if self.bound_sinks.contains_key(old_key) && !now_visible_holes.contains(old_key) {
                    to_hide.insert(old_key.clone());
                }
            }
            for old_key in &to_hide {
                if let Some(&tile_id) = self.tile_ids.get(old_key) {
                    layer.place(tile_id, hidden_tile_placement());
                    layer_touched = true;
                }
            }
            for key in &now_laid_out {
                if now_watched.contains(key)
                    && self.bound_sinks.contains_key(key)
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
                            part: Default::default(),
                        },
                    );
                    layer_touched = true;
                }
            }
        }
        self.last_laid_out = now_laid_out;
        self.last_visible_holes = now_visible_holes;
        layer_touched
    }

    /// Whether somebody who was signed in, or was being signed in, is not any more: by a sign-out, or
    /// because the server ended their session. The core says "signed out" also when it starts and when a
    /// sign-in failed, and what a restart signs in with then still holds.
    fn ends_a_session(&self, event: &ClientEvent) -> bool {
        let ClientEvent::Account(AccountState::SignedOut(why)) = event else {
            return false;
        };
        match self.model.core.account {
            AccountState::Online { .. } => true,
            AccountState::SigningIn => why.is_none(),
            AccountState::SignedOut(_) => false,
        }
    }

    fn sync_call_file(&mut self) {
        if self.restart_normal_requested || self.quitting {
            return;
        }
        let desired = self.desired_call_file();
        if desired != self.last_saved_call {
            self.keep_call(desired);
        }
    }

    /// Has the call that a worker started after this one goes back into written, or its file taken
    /// away. One thread does these one after the other: of two that overlap, the older could be the
    /// one that stays, and a restart would open a microphone that was muted since.
    fn keep_call(&mut self, call: Option<ClientActiveCall>) {
        let Some(path) = &self.state_file else {
            return;
        };
        self.last_saved_call = call.clone();
        match &self.desk.files {
            Some(files) => files.keep_call(path, call),
            None => {
                if let Err(err) = stored::write_call(path, call.as_ref()) {
                    tracing::warn!(%err, "the call could not be saved");
                }
            }
        }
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
        let wait = deadline.saturating_duration_since(Instant::now());
        self.wake_timer = Some(cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let _ = this.update(cx, |app, cx| app.run_tick(cx));
        }));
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
                        Changed::SIDEBAR
                            | Changed::STAGE
                            | Changed::CALL_BAR
                            | Changed::OVERLAY
                            | Changed::CHAT_FEED,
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

    fn pop_out_layer_config(&self) -> Option<VideoLayerConfig> {
        self.main_layer.as_ref().map(|_| VideoLayerConfig {
            adapter_override: self.layer_cfg_adapter.clone(),
            force_software: self.layer_cfg_force_software,
            ..Default::default()
        })
    }

    fn hide_bound_tiles_on(&self, layer: &VideoLayerHandle) {
        if self.hide_bound_tiles_with(layer) {
            layer.commit_deferred();
        }
    }

    fn hide_bound_tiles_with(&self, layer: &dyn TileLayerOps) -> bool {
        let mut touched = false;
        for key in &self.last_laid_out {
            if let Some(&tile_id) = self.tile_ids.get(key) {
                layer.place(tile_id, hidden_tile_placement());
                touched = true;
            }
        }
        for key in self.bound_sinks.keys() {
            if let Some(&tile_id) = self.tile_ids.get(key) {
                layer.place(tile_id, hidden_tile_placement());
                touched = true;
            }
        }
        touched
    }

    fn clear_tile_layer_cache(&mut self) {
        self.bound_sinks.clear();
        self.last_laid_out.clear();
        self.last_visible_holes.clear();
        self.last_picture_sizes.clear();
    }

    fn pop_out_stage(&mut self, cx: &mut Context<Self>) {
        if self.quitting || !self.model.in_call() {
            return;
        }
        let now = Instant::now();
        let outcome = self.model.act(Action::PopOutStage, now);
        self.finish_outcome(outcome, cx);
        self.focus_pop_out_window(cx);
    }

    fn sync_pop_out_window(&mut self, cx: &mut Context<Self>) {
        if self.model.ui.popped_out && !self.quitting {
            if self.pop_out.is_none() && !self.pop_out_opening {
                self.begin_open_pop_out(cx);
            }
        } else if self.pop_out.is_some() {
            self.dock_stage_inner(cx);
        }
    }

    fn begin_open_pop_out(&mut self, cx: &mut Context<Self>) {
        if self.pop_out.is_some() || self.pop_out_opening || self.quitting {
            return;
        }
        self.pop_out_opening = true;
        let app_entity = cx.entity();
        let layer_cfg = self.pop_out_layer_config();
        let task = open_pop_out_window(app_entity, layer_cfg, cx);
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |app, cx| app.finish_open_pop_out(result, cx));
        })
        .detach();
    }

    fn finish_open_pop_out(
        &mut self,
        result: Result<crate::pop_out::OpenedPopOut, String>,
        cx: &mut Context<Self>,
    ) {
        self.pop_out_opening = false;
        let opened = match result {
            Ok(opened) => opened,
            Err(err) => {
                tracing::error!(%err, "failed to open pop-out window; returning stage to main window");
                let outcome = self.model.act(Action::DockStage, Instant::now());
                self.finish_outcome(outcome, cx);
                return;
            }
        };

        // If the call ended or the user docked/quit while the window was opening, tear it down.
        if self.quitting || !self.model.in_call() || !self.model.ui.popped_out {
            if let Some(Ok(layer)) = opened.layer {
                layer.shutdown();
            }
            opened.window.close(cx);
            return;
        }

        let pop_layer = match opened.layer {
            Some(Ok(layer)) => Some(layer),
            Some(Err(reason)) => {
                tracing::error!(%reason, "pop-out video layer failed to open; returning stage to main window");
                opened.window.close(cx);
                let outcome = self.model.act(Action::DockStage, Instant::now());
                self.finish_outcome(outcome, cx);
                return;
            }
            None => None,
        };

        // Hide every tile on the main layer before swapping `CurrentLayer` so only one layer ever
        // holds visible tiles at a time.
        if let Some(main_layer) = &self.main_layer {
            self.hide_bound_tiles_on(main_layer);
        }
        self.clear_tile_layer_cache();

        self.pop_out = Some(PopOutState {
            window: opened.window,
            layer: pop_layer.clone(),
        });

        if let Some(layer) = pop_layer {
            let core = self.core.clone();
            let in_call = self.model.in_call();
            use_for_call(&self.current_layer, layer, || {
                if in_call && let Some(core) = core {
                    core.send(ClientCommand::RestartVideo);
                }
            });
        }

        let outcome = self.model.host(HostChange::NewLayer, Instant::now());
        self.sync_tiles_and_layer(cx);
        let outcome = self.noted(outcome);
        cx.emit(ModelChanged(
            outcome.changed | Changed::STAGE | Changed::TABS | Changed::CALL_BAR,
        ));
        cx.refresh_windows();
    }

    pub(crate) fn dock_stage_from_window_close(&mut self, cx: &mut Context<Self>) {
        if let Some(pop_out) = &mut self.pop_out {
            pop_out.window.is_closing();
        }
        self.dock_stage(cx);
    }

    pub(crate) fn dock_stage(&mut self, cx: &mut Context<Self>) {
        let had_window = self.pop_out.is_some();
        let outcome = self.model.act(Action::DockStage, Instant::now());
        if had_window {
            self.dock_stage_inner(cx);
        }
        self.finish_outcome(outcome, cx);
    }

    fn dock_stage_inner(&mut self, cx: &mut Context<Self>) {
        let was_popped = self.model.ui.popped_out;
        self.model.ui.popped_out = false;

        let main_layer = self.main_layer.clone();
        self.current_layer.set(main_layer.clone());

        let pop_out = self.pop_out.take();
        if let Some(pop_out) = pop_out {
            if let Some(pop_layer) = pop_out.layer {
                self.hide_bound_tiles_on(&pop_layer);
                pop_layer.shutdown();
            }
            pop_out.window.close(cx);
        }

        self.clear_tile_layer_cache();
        if let Some(layer) = main_layer
            && self.model.in_call()
            && !self.quitting
        {
            let core = self.core.clone();
            use_for_call(&self.current_layer, layer, || {
                if let Some(core) = core {
                    core.send(ClientCommand::RestartVideo);
                }
            });
        }

        let host_out = self.model.host(HostChange::NewLayer, Instant::now());
        self.sync_tiles_and_layer(cx);
        if was_popped {
            let outcome = self.noted(host_out);
            cx.emit(ModelChanged(
                outcome.changed | Changed::STAGE | Changed::TABS | Changed::CALL_BAR,
            ));
        } else {
            cx.emit(ModelChanged(host_out.changed | Changed::STAGE));
        }
        cx.refresh_windows();
    }

    fn close_pop_out_for_quit(&mut self, cx: &mut Context<Self>) {
        self.model.ui.popped_out = false;
        if let Some(pop_out) = self.pop_out.take() {
            if let Some(pop_layer) = pop_out.layer {
                self.hide_bound_tiles_on(&pop_layer);
                pop_layer.shutdown();
            }
            pop_out.window.close(cx);
        }
    }

    fn focus_pop_out_window(&mut self, cx: &mut Context<Self>) {
        if let Some(pop_out) = &self.pop_out {
            pop_out.window.bring_to_front(cx);
        }
    }

    fn shutdown_video_layer(&mut self) {
        self.display_awake.set(false);
        self.current_layer.set(None);
        self.recovery.stop(GPU_OPEN_DEADLINE);
        if let Some(pop_out) = self.pop_out.take()
            && let Some(layer) = pop_out.layer
        {
            layer.shutdown();
        }
        if let Some(layer) = self.main_layer.take() {
            layer.shutdown();
        }
    }
}

/// What a fixture has in the place of the two cores. They speak through `wake`, as the real ones do.
fn fixture_cores(
    model: &ClientModel,
    unix_ms: u64,
    wake: &UnboundedSender<Wake>,
) -> (Arc<dyn ClientCore>, Arc<dyn ChatCore>) {
    let (core_wake, chat_wake) = (wake.clone(), wake.clone());
    let core = Arc::new(FixtureCore::new(
        model,
        Arc::new(move |event| {
            let _ = core_wake.send(Wake::Core(event));
        }),
    ));
    let chat = FixtureChat::new(
        unix_ms,
        Arc::new(move |epoch, event| {
            let _ = chat_wake.send(Wake::Chat(epoch, Box::new(event)));
        }),
    );
    (Arc::clone(&core) as _, Arc::new(chat.beside(model, core)))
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

pub(crate) fn load_settings(path: &Path) -> NativeSettings {
    let Ok(bytes) = std::fs::read(path) else {
        return NativeSettings::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn hidden_tile_placement() -> TilePlacement {
    TilePlacement {
        rect: LogicalRect::default(),
        scale: 1.0,
        visible: false,
        z_order: 0,
        fit: ScaleFit::Contain,
        part: Default::default(),
    }
}

fn default_device_name() -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "desktop".into());
    format!("Pylon Native ({host})")
}
