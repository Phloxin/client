//! Offscreen CEF web surface manager owned by `ClientApp`.
//!
//! Keeps live `Surface` handles outside GPUI views (keyed by `RoomId` for activities and
//! `PlayerId` for inline/pop-out/fullscreen YouTube) so moving a room or video across tab, OS
//! fullscreen, and pop-out windows reuses the exact same browser instance with zero reload.

pub(crate) mod avatars;
pub(crate) mod input;
pub(crate) mod theme;
pub(crate) mod visibility;

use std::{
    collections::{BTreeMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use gpui::{AnyWindowHandle, AppContext as _, Context, Entity, RenderImage};
use pylon_activities_api::{
    ActionReply, ActionSendResult, ActivitySound, ClientId, ExportOp, RoomAttachment,
    RoomControllerState, RoomId, RoomStatus, RoomViewSink, StateFrame,
};
use pylon_activities_bundles::{
    BridgeClient, ExportError, PlayerChoice, PlayerOp, UiMessage, UploadLimits, bundle, check_share,
};
use pylon_call_api::{ChannelId, ClientCommand, Cue};
use pylon_call_core::ProgramSources;
use pylon_chat_api::{ChatCommand, ChatEvent, Epoch, PendingUpload, RequestError, UploadSource};
use pylon_client_state::{
    Action, ActivityAction, Changed, ClientModel,
    activities::{FullscreenTarget, HostWindow, PlayerId, PopoutTarget},
    desktop::ActivityPlayer,
};
use pylon_web_host::{
    CannotStart, HelperState, HostConfig, Page, PageEvent, PageMessage, ShellMessage, Stopped,
    Surface, SurfaceEvent, SurfaceSpec, WebHost,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    app::{
        ClientApp, Wake,
        activities::SurfacePlace,
        system,
        web::{
            avatars::build_bridge_clients,
            theme::current_theme_vars,
            visibility::{DroppedImageQueue, TrackedFrame, VisibilityTracker},
        },
    },
    views::{
        activity_renderer,
        media::bgra_to_render_image,
        web_surface::{SurfaceStatus, WebSurfaceView},
    },
};

/// Idle grace period before `pylon-web-helper` shuts down with zero open surfaces.
const HELPER_IDLE_GRACE: Duration = Duration::from_secs(60);

/// Initial CSS size for a newly opened activity surface before its first layout pass.
const INITIAL_ACTIVITY_SIZE: (u32, u32) = (800, 600);
/// Initial CSS size for a newly opened YouTube surface before its first layout pass.
const INITIAL_YOUTUBE_SIZE: (u32, u32) = (430, 242);

/// Disjoint `req_id` range for whiteboard PNG share uploads so `ClientModel`'s composer sends
/// never collide with web export uploads.
const EXPORT_REQ_ID_BASE: u64 = 1_u64 << 62;

/// Identifies one live web surface owned by `WebRuntime`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SurfaceKey {
    Activity(RoomId),
    YouTube(PlayerId),
}

impl SurfaceKey {
    /// Deterministic numeric id for GPUI element keys.
    pub(crate) fn stable_id(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }
}

/// Asynchronous messages from `pylon-web-host`, `RoomViewSink`, and background export/oEmbed tasks
/// delivered onto the UI thread via `Wake::Web`.
pub(super) enum WebWake {
    HelperState(HelperState),
    Surface {
        key: SurfaceKey,
        generation: u64,
        event: SurfaceEvent,
    },
    RoomClientsChanged(RoomId),
    Described {
        room: RoomId,
        generation: u64,
        id: u32,
        title: Option<String>,
        playable: bool,
    },
    ExportDone {
        room: RoomId,
        generation: u64,
        id: u32,
        result: Result<(), ExportError>,
    },
}

struct PendingShare {
    epoch: Epoch,
    room: RoomId,
    generation: u64,
    export_id: u32,
}

enum SurfaceKind {
    Activity {
        room_id: RoomId,
        activity_id: String,
        channel_id: ChannelId,
        ready: bool,
        inited: bool,
        attachment: Option<RoomAttachment>,
        _place: Option<SurfacePlace>,
        last_fullscreen: bool,
        last_clients: Option<Vec<BridgeClient>>,
    },
    YouTube {
        video_id: String,
    },
}

struct SurfaceEntry {
    generation: u64,
    kind: SurfaceKind,
    surface: Option<Arc<Surface>>,
    view: Entity<WebSurfaceView>,
    status: SurfaceStatus,
}

/// Manages the lazy `WebHost`, all open activity and YouTube surfaces, audio slot allocation,
/// multi-window visibility, and per-window `RenderImage` drop queues.
pub(super) struct WebRuntime {
    enabled: bool,
    data_dir: PathBuf,
    wake_tx: UnboundedSender<Wake>,
    program_sources: Option<ProgramSources>,
    host: Option<WebHost>,
    helper_state: HelperState,
    surfaces: BTreeMap<SurfaceKey, SurfaceEntry>,
    next_generation: u64,
    visibility: VisibilityTracker<SurfaceKey, AnyWindowHandle>,
    dropped_images: DroppedImageQueue<AnyWindowHandle, Arc<RenderImage>>,
    /// Card keys that already triggered a warm-up in this session so repaints do not keep
    /// resetting the 60 s idle timer.
    warmed_cards: HashSet<String>,
    pending_shares: BTreeMap<u64, PendingShare>,
    next_export_req_id: u64,
    last_output_delay: Duration,
}

impl WebRuntime {
    pub(super) fn new(
        enabled: bool,
        data_dir: PathBuf,
        wake_tx: UnboundedSender<Wake>,
        program_sources: Option<ProgramSources>,
    ) -> Self {
        Self {
            enabled,
            data_dir,
            wake_tx,
            program_sources,
            host: None,
            helper_state: HelperState::NotStarted,
            surfaces: BTreeMap::new(),
            next_generation: 1,
            visibility: VisibilityTracker::default(),
            dropped_images: DroppedImageQueue::default(),
            warmed_cards: HashSet::new(),
            pending_shares: BTreeMap::new(),
            next_export_req_id: EXPORT_REQ_ID_BASE,
            last_output_delay: Duration::ZERO,
        }
    }

    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        let (wake_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        Self::new(false, PathBuf::new(), wake_tx, None)
    }

    fn ensure_host(&mut self) -> Option<&WebHost> {
        if !self.enabled {
            return None;
        }
        if self.host.is_none() {
            let config = build_host_config(&self.data_dir);
            let wake_tx = self.wake_tx.clone();
            let host = WebHost::new(config, move |state| {
                let _ = wake_tx.send(Wake::Web(WebWake::HelperState(state)));
            });
            if let Some(sources) = &self.program_sources {
                let delay = sources.output_delay();
                host.set_output_delay(delay);
                self.last_output_delay = delay;
            }
            self.host = Some(host);
        }
        self.host.as_ref()
    }

    /// Synchronizes the active audio output device delay into `WebHost` so A/V presentation stays
    /// aligned across device changes.
    pub(super) fn sync_output_delay(&mut self) {
        let (Some(host), Some(sources)) = (&self.host, &self.program_sources) else {
            return;
        };
        let delay = sources.output_delay();
        if delay != self.last_output_delay {
            host.set_output_delay(delay);
            self.last_output_delay = delay;
        }
    }

    /// Starts the helper lazily when a live activity card or YouTube embed first comes on screen.
    pub(super) fn warm_up_for(&mut self, card_key: &str) {
        if !self.enabled {
            return;
        }
        if !self.warmed_cards.insert(card_key.to_owned()) {
            return;
        }
        self.warm_up();
    }

    pub(super) fn warm_up(&mut self) {
        if !self.enabled {
            return;
        }
        if let Some(host) = self.ensure_host() {
            host.warm_up();
        }
    }

    /// Allocates one `ProgramFeed` slot for a web surface, degrading cleanly to silence when all
    /// `MAX_PROGRAM_SOURCES` slots are in use.
    fn allocate_audio_slot(&self, key: &SurfaceKey) -> Option<pylon_call_core::ProgramFeed> {
        let sources = self.program_sources.as_ref()?;
        let feed = sources.add();
        if feed.is_none() {
            tracing::warn!(
                ?key,
                "all program audio slots are in use; opening web surface without audio"
            );
        }
        feed
    }

    /// Tears down all surfaces and drops `WebHost` cleanly during app shutdown.
    pub(super) fn shutdown(&mut self) {
        self.enabled = false;
        self.surfaces.clear();
        self.pending_shares.clear();
        self.warmed_cards.clear();
        self.host = None;
        self.helper_state = HelperState::NotStarted;
    }

    fn next_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        g
    }

    fn queue_dropped_frame(
        &mut self,
        frame: Option<TrackedFrame<AnyWindowHandle, Arc<RenderImage>>>,
        cx: &mut Context<ClientApp>,
    ) {
        let Some(frame) = frame else {
            return;
        };
        let touched = self.dropped_images.enqueue(frame);
        for window in touched {
            let app = cx.weak_entity();
            cx.defer(move |cx| {
                let res = window.update(cx, |_, window, cx| {
                    let _ = app.update(cx, |app, _| {
                        app.drain_web_dropped_images(window);
                    });
                });
                if res.is_err() {
                    let _ = app.update(cx, |app, _| {
                        app.web.dropped_images.discard_window(window);
                    });
                }
            });
        }
    }
}

/// Non-blocking `RoomViewSink` bridging `pylon-activities-core` directly to a live `Surface`.
///
/// Never locks `ClientApp`, touches GPUI, or blocks on the UI thread: `on_state`, `on_volatile`,
/// and `on_reply` post directly through the lock-free channel inside `Surface`, while roster
/// changes signal the UI thread asynchronously so avatar `data:` URLs are built from `ClientModel`.
struct BridgeSink {
    surface: Weak<Surface>,
    room: RoomId,
    wake: UnboundedSender<Wake>,
    state: Mutex<BridgeSinkState>,
}

struct BridgeSinkState {
    last_status: Option<RoomStatus>,
    last_close_reason: Option<String>,
    last_clients: Vec<ClientId>,
}

#[derive(Debug, PartialEq, Eq)]
enum BridgeStatusEvent {
    Connection { joined: bool },
    Closed { reason: Option<String> },
    Active(bool),
}

impl BridgeSinkState {
    fn apply_status(
        &mut self,
        status: RoomStatus,
        close_reason: Option<String>,
    ) -> Vec<BridgeStatusEvent> {
        let mut events = Vec::new();
        if self.last_status != Some(status) {
            self.last_status = Some(status);
            match status {
                RoomStatus::Joined => events.push(BridgeStatusEvent::Connection { joined: true }),
                RoomStatus::Reconnecting => {
                    events.push(BridgeStatusEvent::Connection { joined: false });
                }
                RoomStatus::Closed => {
                    self.last_close_reason = close_reason.clone();
                    events.push(BridgeStatusEvent::Closed {
                        reason: close_reason,
                    });
                    events.push(BridgeStatusEvent::Active(false));
                }
                RoomStatus::Failed => events.push(BridgeStatusEvent::Active(false)),
                RoomStatus::Connecting => {}
            }
        } else if status == RoomStatus::Closed && close_reason != self.last_close_reason {
            self.last_close_reason = close_reason.clone();
            events.push(BridgeStatusEvent::Closed {
                reason: close_reason,
            });
        }
        events
    }
}

impl BridgeSink {
    fn new(
        surface: Weak<Surface>,
        room: RoomId,
        wake: UnboundedSender<Wake>,
        initial_clients: Vec<ClientId>,
    ) -> Self {
        Self {
            surface,
            room,
            wake,
            state: Mutex::new(BridgeSinkState {
                last_status: None,
                last_close_reason: None,
                last_clients: initial_clients,
            }),
        }
    }
}

impl RoomViewSink for BridgeSink {
    fn on_state(&self, frame: StateFrame) {
        if let Some(surface) = self.surface.upgrade() {
            surface.post(PageMessage::State(&frame));
        }
    }

    fn on_volatile(&self, payload: &[u8]) {
        if let Some(surface) = self.surface.upgrade() {
            surface.post(PageMessage::Volatile(payload));
        }
    }

    fn on_reply(&self, reply: ActionReply) {
        let Some(surface) = self.surface.upgrade() else {
            return;
        };
        match reply {
            ActionReply::Ok { id, generation } => {
                surface.post(PageMessage::Ok { id, generation });
            }
            ActionReply::Rejected { id, reason } => {
                surface.post(PageMessage::Rejected {
                    id,
                    reason: &reason,
                });
            }
        }
    }

    fn on_status(&self, state: RoomControllerState) {
        let Some(surface) = self.surface.upgrade() else {
            return;
        };
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for event in guard.apply_status(state.status, state.close_reason) {
            match event {
                BridgeStatusEvent::Connection { joined } => {
                    surface.post(PageMessage::Connection { joined });
                }
                BridgeStatusEvent::Closed { reason } => {
                    surface.post(PageMessage::Closed {
                        reason: reason.as_deref(),
                    });
                }
                BridgeStatusEvent::Active(on) => surface.post(PageMessage::Active(on)),
            }
        }
        if guard.last_clients != state.clients {
            guard.last_clients = state.clients;
            let _ = self
                .wake
                .send(Wake::Web(WebWake::RoomClientsChanged(self.room.clone())));
        }
    }
}

fn player_choice(settings: ActivityPlayer) -> PlayerChoice {
    PlayerChoice {
        volume: settings.volume.min(100),
        muted: settings.muted,
        captions: settings.subtitles,
    }
}

fn sound_to_cue(sound: ActivitySound) -> Cue {
    match sound {
        ActivitySound::Deal => Cue::ActivityCardDeal,
        ActivitySound::Slide => Cue::ActivityCardSlide,
        ActivitySound::Shuffle => Cue::ActivityCardShuffle,
        ActivitySound::Place => Cue::ActivityCardPlace,
    }
}

fn is_room_fullscreen(model: &ClientModel, room_id: &RoomId) -> bool {
    let target = FullscreenTarget::Activity(room_id.clone());
    if model.activities.fullscreen(HostWindow::Main) == Some(&target) {
        return true;
    }
    model
        .activities
        .popout_of(room_id)
        .is_some_and(|id| model.activities.fullscreen(HostWindow::Popout(id)) == Some(&target))
}

impl ClientApp {
    /// Warms up the lazy web helper on demand.
    #[allow(dead_code)] // Exposed for callers warming up without per-card deduplication.
    pub(crate) fn warm_up_web(&mut self) {
        if !self.quitting {
            self.web.warm_up();
        }
    }

    pub(crate) fn warm_up_web_for(&mut self, card_key: &str) {
        if !self.quitting {
            self.web.warm_up_for(card_key);
        }
    }

    pub(crate) fn activity_surface_view(&self, room: &RoomId) -> Option<Entity<WebSurfaceView>> {
        self.web
            .surfaces
            .get(&SurfaceKey::Activity(room.clone()))
            .map(|entry| entry.view.clone())
    }

    pub(crate) fn youtube_surface_view(&self, player: PlayerId) -> Option<Entity<WebSurfaceView>> {
        self.web
            .surfaces
            .get(&SurfaceKey::YouTube(player))
            .map(|entry| entry.view.clone())
    }

    /// Pushes updated CSS theme variables to every open activity surface when the theme or font
    /// changes.
    pub(super) fn push_web_theme(&self) {
        if self.web.surfaces.is_empty() {
            return;
        }
        let vars = current_theme_vars();
        for entry in self.web.surfaces.values() {
            if matches!(entry.kind, SurfaceKind::Activity { .. })
                && let Some(surface) = entry.surface.as_ref()
            {
                surface.post(PageMessage::Theme(&vars));
            }
        }
    }

    /// Synchronizes open web surfaces against `ClientModel`: opens newly active rooms and YouTube
    /// players, closes gone ones, retries `Init` for rooms that just finished joining, and updates
    /// Watch Together's fullscreen state.
    pub(super) fn reconcile_web_surfaces(&mut self, changed: Changed, cx: &mut Context<Self>) {
        if !self.web.enabled || self.quitting {
            return;
        }

        if changed.intersects(Changed::SIGN_IN) && self.model.chat.messages.epoch().is_none() {
            self.web.warmed_cards.clear();
        }

        // 1. Collect desired activity rooms backed by web bundles (excluding natively handled ones).
        let mut desired_activities: BTreeMap<RoomId, (String, ChannelId)> = BTreeMap::new();
        for (room_id, session) in self.model.activities.sessions() {
            let activity_id = &session.room.activity_id;
            if bundle(activity_id).is_some()
                && !activity_renderer::registry(cx).is_handled_natively(activity_id)
            {
                desired_activities.insert(
                    room_id.clone(),
                    (activity_id.clone(), session.room.channel_id.clone()),
                );
            }
        }

        // 2. Collect desired YouTube players (inline + all YouTube pop-out windows).
        let mut desired_youtube: BTreeMap<PlayerId, String> = BTreeMap::new();
        if let Some(inline) = self.model.activities.inline() {
            desired_youtube.insert(inline.player, inline.video_id.clone());
        }
        for popout in self.model.activities.popouts().values() {
            if let (PopoutTarget::YouTube { video_id, .. }, Some(player_id)) =
                (&popout.target, popout.player)
            {
                desired_youtube.insert(player_id, video_id.clone());
            }
        }

        // 3. Remove surfaces whose room or player is no longer active.
        let to_remove: Vec<SurfaceKey> = self
            .web
            .surfaces
            .keys()
            .filter(|key| match key {
                SurfaceKey::Activity(room_id) => !desired_activities.contains_key(room_id),
                SurfaceKey::YouTube(player_id) => !desired_youtube.contains_key(player_id),
            })
            .cloned()
            .collect();
        for key in to_remove {
            self.remove_web_surface(&key, cx);
        }

        // 4. Open newly active activity surfaces.
        for (room_id, (activity_id, channel_id)) in desired_activities {
            let key = SurfaceKey::Activity(room_id.clone());
            if !self.web.surfaces.contains_key(&key) {
                self.open_activity_surface(room_id, activity_id, channel_id, cx);
            }
        }

        // 5. Open newly active YouTube surfaces.
        for (player_id, video_id) in desired_youtube {
            let key = SurfaceKey::YouTube(player_id);
            if !self.web.surfaces.contains_key(&key) {
                self.open_youtube_surface(player_id, video_id, cx);
            }
        }

        // 6. Complete deferred `Init` + `attach` for bundles that said `ready` before join finished,
        //    and sync fullscreen state & roster avatars.
        let activity_rooms: Vec<RoomId> = self
            .web
            .surfaces
            .keys()
            .filter_map(|key| match key {
                SurfaceKey::Activity(id) => Some(id.clone()),
                SurfaceKey::YouTube(_) => None,
            })
            .collect();
        let roster_changed = changed.intersects(Changed::ROSTER | Changed::ACTIVITIES);
        for room_id in activity_rooms {
            self.try_init_and_attach_activity(&room_id);
            self.sync_activity_fullscreen(&room_id);
            if roster_changed {
                self.sync_activity_clients(&room_id);
            }
        }
    }

    /// Rebroadcasts roster clients (including updated avatar `data:` URLs) to every initialized
    /// activity surface after an avatar finishes downloading or decoding.
    pub(super) fn sync_web_avatars(&mut self) {
        let rooms: Vec<RoomId> = self
            .web
            .surfaces
            .keys()
            .filter_map(|key| match key {
                SurfaceKey::Activity(id) => Some(id.clone()),
                SurfaceKey::YouTube(_) => None,
            })
            .collect();
        for room_id in rooms {
            self.sync_activity_clients(&room_id);
        }
    }

    fn open_activity_surface(
        &mut self,
        room_id: RoomId,
        activity_id: String,
        channel_id: ChannelId,
        cx: &mut Context<Self>,
    ) {
        let key = SurfaceKey::Activity(room_id.clone());
        let generation = self.web.next_generation();
        let (surface, status) = self.spawn_surface(
            &key,
            generation,
            Page::Activity {
                activity_id: activity_id.clone(),
                theme: current_theme_vars(),
                player: player_choice(self.model.activities.player()),
            },
            INITIAL_ACTIVITY_SIZE,
        );
        let place = surface.as_ref().map(|s| {
            let weak = Arc::downgrade(s);
            self.register_activity_surface(&room_id, move || {
                if let Some(surface) = weak.upgrade() {
                    surface.post(PageMessage::Active(false));
                }
            })
        });
        let app_weak = cx.weak_entity();
        let view = cx.new(|cx| {
            WebSurfaceView::new(
                app_weak,
                key.clone(),
                surface.clone(),
                status.clone(),
                None,
                cx,
            )
        });
        let last_fullscreen = is_room_fullscreen(&self.model, &room_id);
        self.web.visibility.add_surface(key.clone());
        self.web.surfaces.insert(
            key,
            SurfaceEntry {
                generation,
                kind: SurfaceKind::Activity {
                    room_id,
                    activity_id,
                    channel_id,
                    ready: false,
                    inited: false,
                    attachment: None,
                    _place: place,
                    last_fullscreen,
                    last_clients: None,
                },
                surface,
                view,
                status,
            },
        );
    }

    fn open_youtube_surface(
        &mut self,
        player_id: PlayerId,
        video_id: String,
        cx: &mut Context<Self>,
    ) {
        let key = SurfaceKey::YouTube(player_id);
        let generation = self.web.next_generation();
        let (surface, status) = self.spawn_surface(
            &key,
            generation,
            Page::YouTube {
                video_id: video_id.clone(),
            },
            INITIAL_YOUTUBE_SIZE,
        );
        let app_weak = cx.weak_entity();
        let view = cx.new(|cx| {
            WebSurfaceView::new(
                app_weak,
                key.clone(),
                surface.clone(),
                status.clone(),
                Some(video_id.clone()),
                cx,
            )
        });
        self.web.visibility.add_surface(key.clone());
        self.web.surfaces.insert(
            key,
            SurfaceEntry {
                generation,
                kind: SurfaceKind::YouTube { video_id },
                surface,
                view,
                status,
            },
        );
    }

    fn spawn_surface(
        &mut self,
        key: &SurfaceKey,
        generation: u64,
        page: Page,
        (width, height): (u32, u32),
    ) -> (Option<Arc<Surface>>, SurfaceStatus) {
        self.web.sync_output_delay();
        let sound = self.web.allocate_audio_slot(key);
        let mut spec = SurfaceSpec::new(page, width, height, 1.0);
        spec.sound = sound;
        let wake_tx = self.web.wake_tx.clone();
        let event_key = key.clone();
        let Some(host) = self.web.ensure_host() else {
            return (None, SurfaceStatus::OpenFailed("web host disabled".into()));
        };
        match host.open(spec, move |event| {
            let _ = wake_tx.send(Wake::Web(WebWake::Surface {
                key: event_key.clone(),
                generation,
                event,
            }));
        }) {
            Ok(surface) => (Some(Arc::new(surface)), SurfaceStatus::Running),
            Err(error) => {
                tracing::warn!(?key, %error, "failed to open web surface");
                (None, SurfaceStatus::OpenFailed(error.to_string()))
            }
        }
    }

    fn remove_web_surface(&mut self, key: &SurfaceKey, cx: &mut Context<Self>) {
        self.web.visibility.remove_surface(key);
        let Some(entry) = self.web.surfaces.remove(key) else {
            return;
        };
        // Detach the view's `Arc<Surface>` synchronously so the surface and its audio slot are
        // dropped before any replacement surface opens, even if GPUI has not dropped the view yet.
        let old = entry.view.update(cx, |view, _| view.detach_surface());
        drop(entry);
        self.web.queue_dropped_frame(old, cx);
    }

    /// Tears down a dead or errored surface, opens a fresh one in its place, and keeps
    /// `RoomController` intact so the fresh bundle re-attaches on `Ready` and replays `state_log`.
    pub(crate) fn reload_web_surface(&mut self, key: &SurfaceKey, cx: &mut Context<Self>) {
        let Some(existing) = self.web.surfaces.get(key) else {
            return;
        };
        let spec_info = match &existing.kind {
            SurfaceKind::Activity {
                room_id,
                activity_id,
                ..
            } => (
                Page::Activity {
                    activity_id: activity_id.clone(),
                    theme: current_theme_vars(),
                    player: player_choice(self.model.activities.player()),
                },
                INITIAL_ACTIVITY_SIZE,
                Some(room_id.clone()),
            ),
            SurfaceKind::YouTube { video_id } => (
                Page::YouTube {
                    video_id: video_id.clone(),
                },
                INITIAL_YOUTUBE_SIZE,
                None,
            ),
        };
        // Detach the old room attachment and release both the runtime's and the view's
        // `Arc<Surface>` synchronously before spawning the replacement so its audio slot is freed.
        let detached_frame = if let Some(entry) = self.web.surfaces.get_mut(key) {
            if let SurfaceKind::Activity {
                ready,
                inited,
                attachment,
                _place,
                last_clients,
                ..
            } = &mut entry.kind
            {
                *ready = false;
                *inited = false;
                *attachment = None;
                *_place = None;
                *last_clients = None;
            }
            entry.surface = None;
            let view = entry.view.clone();
            view.update(cx, |view, _| view.detach_surface())
        } else {
            None
        };
        self.web.queue_dropped_frame(detached_frame, cx);

        let generation = self.web.next_generation();
        let (page, size, room_for_place) = spec_info;
        let (surface, status) = self.spawn_surface(key, generation, page, size);
        let place = room_for_place.and_then(|room_id| {
            let s = surface.as_ref()?;
            let weak = Arc::downgrade(s);
            Some(self.register_activity_surface(&room_id, move || {
                if let Some(surface) = weak.upgrade() {
                    surface.post(PageMessage::Active(false));
                }
            }))
        });

        let old_frame = if let Some(entry) = self.web.surfaces.get_mut(key) {
            entry.generation = generation;
            entry.surface = surface.clone();
            entry.status = status.clone();
            if let SurfaceKind::Activity { _place, .. } = &mut entry.kind {
                *_place = place;
            }
            entry
                .view
                .update(cx, |view, cx| view.set_surface(surface, status, cx))
        } else {
            None
        };
        self.web.queue_dropped_frame(old_frame, cx);
    }

    /// Closes an inline or popped-out YouTube player when the user presses Close in its error view.
    pub(crate) fn close_youtube_surface(&mut self, key: &SurfaceKey, cx: &mut Context<Self>) {
        let SurfaceKey::YouTube(player_id) = *key else {
            return;
        };
        if self
            .model
            .activities
            .inline()
            .is_some_and(|inline| inline.player == player_id)
        {
            self.act(Action::Activity(ActivityAction::StopInline), cx);
            return;
        }
        let popout_id = self
            .model
            .activities
            .popouts()
            .iter()
            .find_map(|(id, popout)| (popout.player == Some(player_id)).then_some(*id));
        if let Some(popout_id) = popout_id {
            self.act(Action::Activity(ActivityAction::ClosePopout(popout_id)), cx);
        }
    }

    // ── Window visibility & per-window RenderImage dropping ──────────────────

    pub(crate) fn begin_web_window_frame(&mut self, window: AnyWindowHandle) {
        self.web.visibility.begin_window_frame(window);
    }

    pub(crate) fn mark_web_surface_painted(&mut self, window: AnyWindowHandle, key: &SurfaceKey) {
        if self.web.visibility.mark_painted(window, key)
            && let Some(entry) = self.web.surfaces.get(key)
            && let Some(surface) = entry.surface.as_ref()
        {
            surface.set_hidden(false);
        }
    }

    pub(crate) fn end_web_window_frame(&mut self, window: AnyWindowHandle) {
        let transitions = self.web.visibility.end_window_frame(window);
        self.apply_visibility_transitions(transitions);
    }

    pub(crate) fn web_window_hidden(&mut self, window: AnyWindowHandle) {
        let transitions = self.web.visibility.set_window_hidden(window);
        self.apply_visibility_transitions(transitions);
    }

    pub(crate) fn web_window_closed(&mut self, window: AnyWindowHandle) {
        self.web.dropped_images.discard_window(window);
        let transitions = self.web.visibility.window_closed(window);
        self.apply_visibility_transitions(transitions);
    }

    fn apply_visibility_transitions(&self, transitions: Vec<(SurfaceKey, bool)>) {
        for (key, hidden) in transitions {
            if let Some(entry) = self.web.surfaces.get(&key)
                && let Some(surface) = entry.surface.as_ref()
            {
                surface.set_hidden(hidden);
            }
        }
    }

    /// Drops any replaced or closed web surface `RenderImage` textures owned by `window`.
    pub(crate) fn drain_web_dropped_images(&mut self, window: &mut gpui::Window) {
        for image in self.web.dropped_images.drain_window(window.window_handle()) {
            let _ = window.drop_image(image);
        }
    }

    // ── Handling WebWake events on the UI thread ─────────────────────────────

    pub(super) fn handle_web_wake(&mut self, wake: WebWake, cx: &mut Context<Self>) {
        match wake {
            WebWake::HelperState(state) => {
                self.web.helper_state = state.clone();
                if let HelperState::CannotStart(why) = state {
                    self.propagate_cannot_start(&why, cx);
                }
            }
            WebWake::Surface {
                key,
                generation,
                event,
            } => {
                self.on_surface_event(key, generation, event, cx);
            }
            WebWake::RoomClientsChanged(room_id) => {
                self.sync_activity_clients(&room_id);
            }
            WebWake::Described {
                room,
                generation,
                id,
                title,
                playable,
            } => {
                let key = SurfaceKey::Activity(room);
                if let Some(entry) = self.web.surfaces.get(&key)
                    && entry.generation == generation
                    && let Some(surface) = entry.surface.as_ref()
                {
                    surface.post(PageMessage::Described {
                        id,
                        title: title.as_deref(),
                        playable,
                    });
                }
            }
            WebWake::ExportDone {
                room,
                generation,
                id,
                result,
            } => {
                let key = SurfaceKey::Activity(room);
                if let Some(entry) = self.web.surfaces.get(&key)
                    && entry.generation == generation
                    && let Some(surface) = entry.surface.as_ref()
                {
                    surface.post(PageMessage::Export { id, result });
                }
            }
        }
    }

    fn propagate_cannot_start(&mut self, why: &CannotStart, cx: &mut Context<Self>) {
        let status = SurfaceStatus::CannotStart(why.clone());
        for entry in self.web.surfaces.values_mut() {
            if entry.status.is_running() {
                entry.status = status.clone();
                entry.surface = None;
                let view = entry.view.clone();
                view.update(cx, |v, cx| v.set_status(status.clone(), cx));
            }
        }
    }

    fn on_surface_event(
        &mut self,
        key: SurfaceKey,
        generation: u64,
        event: SurfaceEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.web.surfaces.get(&key) else {
            return;
        };
        if entry.generation != generation {
            return;
        }
        let view = entry.view.clone();
        match event {
            SurfaceEvent::FrameReady => {
                let frame = entry.surface.as_ref().and_then(|s| s.take_frame());
                if let Some(frame) = frame
                    && let Some(image) =
                        bgra_to_render_image(frame.width, frame.height, frame.pixels)
                {
                    let old = view.update(cx, |v, cx| v.replace_frame(image, cx));
                    self.web.queue_dropped_frame(old, cx);
                }
            }
            SurfaceEvent::Cursor(cursor) => {
                view.update(cx, |v, cx| v.set_cursor(cursor, cx));
            }
            SurfaceEvent::Tooltip(text) => {
                view.update(cx, |v, cx| v.set_tooltip(text, cx));
            }
            SurfaceEvent::TextField(focused) => {
                view.update(cx, |v, cx| v.set_text_field(focused, cx));
            }
            SurfaceEvent::Composing(rects) => {
                view.update(cx, |v, _| v.set_composing(rects));
            }
            SurfaceEvent::OpenExternal { url, by_user } => {
                if by_user {
                    self.open_link(&url, cx);
                }
            }
            SurfaceEvent::Stopped(stopped) => {
                self.on_surface_stopped(&key, generation, stopped, cx);
            }
            SurfaceEvent::Page(page_event) => {
                self.on_page_event(&key, generation, page_event, cx);
            }
        }
    }

    fn on_surface_stopped(
        &mut self,
        key: &SurfaceKey,
        generation: u64,
        stopped: Stopped,
        cx: &mut Context<Self>,
    ) {
        let status = match stopped {
            Stopped::CannotStart(why) => SurfaceStatus::CannotStart(why),
            other => SurfaceStatus::Stopped(other),
        };
        let Some(entry) = self.web.surfaces.get_mut(key) else {
            return;
        };
        if entry.generation != generation {
            return;
        }
        entry.surface = None;
        entry.status = status.clone();
        let room_to_clear_audible = match &mut entry.kind {
            SurfaceKind::Activity {
                room_id,
                attachment,
                ready,
                inited,
                ..
            } => {
                *attachment = None;
                *ready = false;
                *inited = false;
                Some(room_id.clone())
            }
            SurfaceKind::YouTube { .. } => None,
        };
        let view = entry.view.clone();
        let old_frame = view.update(cx, |v, cx| v.set_surface(None, status, cx));
        self.web.queue_dropped_frame(old_frame, cx);
        if let Some(room_id) = room_to_clear_audible {
            self.activity_audible(&room_id, false, cx);
        }
    }

    fn on_page_event(
        &mut self,
        key: &SurfaceKey,
        generation: u64,
        event: PageEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            PageEvent::Bundle(message) => {
                if let SurfaceKey::Activity(room_id) = key {
                    self.on_bundle_message(room_id.clone(), generation, message, cx);
                }
            }
            PageEvent::Shell(message) => {
                self.on_shell_message(key, generation, message, cx);
            }
            PageEvent::Dropped(why) => {
                tracing::debug!(?key, %why, "dropped web page message");
            }
            PageEvent::Document { .. } => {}
        }
    }

    fn on_bundle_message(
        &mut self,
        room_id: RoomId,
        generation: u64,
        message: UiMessage,
        cx: &mut Context<Self>,
    ) {
        let key = SurfaceKey::Activity(room_id.clone());
        match message {
            UiMessage::Ready => {
                if let Some(room) = self.activity_room(&room_id) {
                    room.set_busy(false);
                }
                if let Some(entry) = self.web.surfaces.get_mut(&key)
                    && entry.generation == generation
                    && let SurfaceKind::Activity {
                        ready,
                        inited,
                        attachment,
                        last_clients,
                        ..
                    } = &mut entry.kind
                {
                    *ready = true;
                    *inited = false;
                    *attachment = None;
                    *last_clients = None;
                }
                self.try_init_and_attach_activity(&room_id);
            }
            UiMessage::Action { id, data } => {
                let (view_id, surface) = match self.web.surfaces.get(&key) {
                    Some(entry) if entry.generation == generation => {
                        let view_id = match &entry.kind {
                            SurfaceKind::Activity {
                                attachment: Some(att),
                                ..
                            } => Some(att.view_id()),
                            _ => None,
                        };
                        (view_id, entry.surface.clone())
                    }
                    _ => return,
                };
                let result = match (self.activity_room(&room_id), view_id) {
                    (Some(room), Some(view_id)) => room.send_action(view_id, id, data),
                    _ => ActionSendResult::NotConnected,
                };
                if result != ActionSendResult::Sent
                    && let Some(surface) = surface
                {
                    surface.post(PageMessage::Rejected {
                        id,
                        reason: result.as_str(),
                    });
                }
            }
            UiMessage::Input(payload) => {
                if let Some(room) = self.activity_room(&room_id) {
                    let _ = room.send_input(payload);
                }
            }
            UiMessage::Status { busy } => {
                if let Some(room) = self.activity_room(&room_id) {
                    room.set_busy(busy);
                }
            }
            UiMessage::Fullscreen { on } => {
                self.activity_fullscreen(&room_id, on, cx);
            }
            UiMessage::Sound(sound) => {
                if self.web.visibility.is_visible(&key) {
                    self.send_command(ClientCommand::PlayCue(sound_to_cue(sound)));
                }
            }
            UiMessage::Player(PlayerOp::Describe { id, video_id }) => {
                self.describe_video_for_activity(room_id, generation, id, video_id, cx);
            }
            UiMessage::Export { op, id, name, data } => {
                self.export_activity_png(room_id, generation, op, id, name, data, cx);
            }
            UiMessage::ActionRefused { .. }
            | UiMessage::ExportRefused { .. }
            | UiMessage::Player(_) => {}
        }
    }

    fn on_shell_message(
        &mut self,
        key: &SurfaceKey,
        generation: u64,
        message: ShellMessage,
        cx: &mut Context<Self>,
    ) {
        match message {
            ShellMessage::Audible { on } => {
                if let SurfaceKey::Activity(room_id) = key {
                    self.activity_audible(room_id, on, cx);
                }
            }
            ShellMessage::Volume { volume, muted } => {
                let mut player = self.model.activities.player();
                player.volume = volume.min(100);
                player.muted = muted;
                self.act(Action::Activity(ActivityAction::SetPlayer(player)), cx);
            }
            ShellMessage::Captions { on } => {
                let mut player = self.model.activities.player();
                player.subtitles = on;
                self.act(Action::Activity(ActivityAction::SetPlayer(player)), cx);
            }
            ShellMessage::Error { code } => {
                if let SurfaceKey::YouTube(_) = key
                    && let Some(entry) = self.web.surfaces.get_mut(key)
                    && entry.generation == generation
                {
                    let status = SurfaceStatus::VideoError(code);
                    entry.status = status.clone();
                    let view = entry.view.clone();
                    view.update(cx, |v, cx| v.set_status(status, cx));
                }
            }
            ShellMessage::State { .. } => {}
        }
    }

    fn try_init_and_attach_activity(&mut self, room_id: &RoomId) {
        let key = SurfaceKey::Activity(room_id.clone());
        let (should_init, surface) = match self.web.surfaces.get(&key) {
            Some(entry) => match &entry.kind {
                SurfaceKind::Activity { ready, inited, .. } => {
                    (*ready && !*inited, entry.surface.clone())
                }
                SurfaceKind::YouTube { .. } => return,
            },
            None => return,
        };
        if !should_init {
            return;
        }
        let (Some(surface), Some(room)) = (surface, self.activity_room(room_id)) else {
            return;
        };
        let snap = room.state_snapshot();
        let Some(you) = snap.you.clone() else {
            // Room is still connecting; retry once `Joined` populates `you`.
            return;
        };
        let clients = build_bridge_clients(&snap.clients, &self.model);
        let theme = current_theme_vars();
        surface.post(PageMessage::Init {
            you: &you,
            creator: snap.creator.as_ref(),
            clients: &clients,
            clock_offset_ms: snap.clock_offset_ms,
        });
        surface.post(PageMessage::Theme(&theme));
        let sink = BridgeSink::new(
            Arc::downgrade(&surface),
            room_id.clone(),
            self.web.wake_tx.clone(),
            snap.clients,
        );
        let att = room.attach(Box::new(sink));
        let fullscreen = is_room_fullscreen(&self.model, room_id);
        if fullscreen {
            surface.post(PageMessage::Fullscreen { on: true });
        }
        if let Some(entry) = self.web.surfaces.get_mut(&key)
            && let SurfaceKind::Activity {
                inited,
                attachment,
                last_clients,
                last_fullscreen,
                ..
            } = &mut entry.kind
        {
            *inited = true;
            *attachment = Some(att);
            *last_clients = Some(clients);
            *last_fullscreen = fullscreen;
        }
    }

    fn sync_activity_fullscreen(&mut self, room_id: &RoomId) {
        let fullscreen = is_room_fullscreen(&self.model, room_id);
        let key = SurfaceKey::Activity(room_id.clone());
        let Some(entry) = self.web.surfaces.get_mut(&key) else {
            return;
        };
        if let SurfaceKind::Activity {
            inited,
            last_fullscreen,
            ..
        } = &mut entry.kind
            && *inited
            && *last_fullscreen != fullscreen
        {
            *last_fullscreen = fullscreen;
            if let Some(surface) = entry.surface.as_ref() {
                surface.post(PageMessage::Fullscreen { on: fullscreen });
            }
        }
    }

    fn sync_activity_clients(&mut self, room_id: &RoomId) {
        let key = SurfaceKey::Activity(room_id.clone());
        let Some(room) = self.activity_room(room_id) else {
            return;
        };
        let snap = room.state_snapshot();
        let clients = build_bridge_clients(&snap.clients, &self.model);
        let Some(entry) = self.web.surfaces.get_mut(&key) else {
            return;
        };
        if let SurfaceKind::Activity {
            inited,
            last_clients,
            ..
        } = &mut entry.kind
            && *inited
            && last_clients.as_ref() != Some(&clients)
        {
            if let Some(surface) = entry.surface.as_ref() {
                surface.post(PageMessage::Clients(&clients));
            }
            *last_clients = Some(clients);
        }
    }

    fn describe_video_for_activity(
        &mut self,
        room_id: RoomId,
        generation: u64,
        id: u32,
        video_id: String,
        cx: &mut Context<Self>,
    ) {
        let (Some(chat), Some(epoch)) = (self.chat.clone(), self.model.chat.messages.epoch())
        else {
            let _ = self.web.wake_tx.send(Wake::Web(WebWake::Described {
                room: room_id,
                generation,
                id,
                title: None,
                playable: true,
            }));
            return;
        };
        let lookup = chat.describe_video(epoch, &video_id);
        let wake_tx = self.web.wake_tx.clone();
        cx.spawn(async move |_, _| {
            let described = lookup.await;
            let _ = wake_tx.send(Wake::Web(WebWake::Described {
                room: room_id,
                generation,
                id,
                title: described.title,
                playable: described.playable,
            }));
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn export_activity_png(
        &mut self,
        room_id: RoomId,
        generation: u64,
        op: ExportOp,
        id: u32,
        name: String,
        data: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        match op {
            ExportOp::Save => {
                let chosen = cx.prompt_for_new_path(&system::downloads_folder(), Some(&name));
                let wake_tx = self.web.wake_tx.clone();
                cx.spawn(async move |_, cx| {
                    let dest = match chosen.await {
                        Ok(Ok(Some(path))) => path,
                        Ok(Ok(None)) | Err(_) => {
                            let _ = wake_tx.send(Wake::Web(WebWake::ExportDone {
                                room: room_id,
                                generation,
                                id,
                                result: Err(ExportError::Canceled),
                            }));
                            return;
                        }
                        Ok(Err(err)) => {
                            tracing::warn!(%err, "failed to open save dialog for activity export");
                            let _ = wake_tx.send(Wake::Web(WebWake::ExportDone {
                                room: room_id,
                                generation,
                                id,
                                result: Err(ExportError::Failed),
                            }));
                            return;
                        }
                    };
                    let written = cx
                        .background_executor()
                        .spawn(async move { std::fs::write(dest, &data) })
                        .await;
                    let result = match written {
                        Ok(()) => Ok(()),
                        Err(err) => {
                            tracing::warn!(%err, "failed to save activity export");
                            Err(ExportError::Failed)
                        }
                    };
                    let _ = wake_tx.send(Wake::Web(WebWake::ExportDone {
                        room: room_id,
                        generation,
                        id,
                        result,
                    }));
                })
                .detach();
            }
            ExportOp::Share => {
                let key = SurfaceKey::Activity(room_id.clone());
                let channel_id = match self.web.surfaces.get(&key) {
                    Some(entry) => match &entry.kind {
                        SurfaceKind::Activity { channel_id, .. } => channel_id.clone(),
                        SurfaceKind::YouTube { .. } => return,
                    },
                    None => return,
                };
                let (Some(chat), Some(epoch)) =
                    (self.chat.clone(), self.model.chat.messages.epoch())
                else {
                    self.reply_export(&room_id, generation, id, Err(ExportError::NotConnected));
                    return;
                };
                let limits = self.model.chat.limits.as_ref().map(|l| UploadLimits {
                    attachment_bytes: l.attachment_bytes.unwrap_or(u64::MAX),
                    message_upload_bytes: l.message_upload_bytes.unwrap_or(u64::MAX),
                });
                if let Err(err) = check_share(data.len(), limits) {
                    self.reply_export(&room_id, generation, id, Err(err));
                    return;
                }
                let req_id = self.web.next_export_req_id;
                self.web.next_export_req_id = self.web.next_export_req_id.wrapping_add(1);
                self.web.pending_shares.insert(
                    req_id,
                    PendingShare {
                        epoch,
                        room: room_id,
                        generation,
                        export_id: id,
                    },
                );
                let size = data.len() as u64;
                chat.send(
                    epoch,
                    ChatCommand::SendMessage {
                        req_id,
                        channel: channel_id,
                        content: String::new(),
                        reply_to: None,
                        attachments: vec![PendingUpload {
                            filename: name,
                            content_type: "image/png".to_owned(),
                            size,
                            source: UploadSource::Bytes(data.into()),
                            description: String::new(),
                            public: false,
                        }],
                    },
                );
            }
        }
    }

    fn reply_export(
        &self,
        room_id: &RoomId,
        generation: u64,
        id: u32,
        result: Result<(), ExportError>,
    ) {
        let key = SurfaceKey::Activity(room_id.clone());
        if let Some(entry) = self.web.surfaces.get(&key)
            && entry.generation == generation
            && let Some(surface) = entry.surface.as_ref()
        {
            surface.post(PageMessage::Export { id, result });
        }
    }

    /// Intercepts `ChatEvent` answers belonging to in-flight activity PNG share uploads so they
    /// reply to the bundle without triggering composer send cues or error banners.
    pub(super) fn handle_web_export_chat_event(&mut self, epoch: Epoch, event: &ChatEvent) -> bool {
        match event {
            ChatEvent::SessionOpened { .. } | ChatEvent::SessionClosed => {
                let pending = std::mem::take(&mut self.web.pending_shares);
                for share in pending.into_values() {
                    self.reply_export(
                        &share.room,
                        share.generation,
                        share.export_id,
                        Err(ExportError::NotConnected),
                    );
                }
                false
            }
            ChatEvent::UploadProgress { req_id, .. } => {
                self.web.pending_shares.contains_key(req_id)
            }
            ChatEvent::SendDone { req_id, .. } => {
                let Some(share) = self.web.pending_shares.remove(req_id) else {
                    return false;
                };
                if share.epoch == epoch {
                    self.reply_export(&share.room, share.generation, share.export_id, Ok(()));
                }
                true
            }
            ChatEvent::SendFailed { req_id, error, .. } => {
                let Some(share) = self.web.pending_shares.remove(req_id) else {
                    return false;
                };
                if share.epoch == epoch {
                    let err = match error {
                        RequestError::Refused { status: 413, .. } => ExportError::TooLarge,
                        _ => ExportError::Failed,
                    };
                    self.reply_export(&share.room, share.generation, share.export_id, Err(err));
                }
                true
            }
            _ => false,
        }
    }
}

// ── Helper binary discovery & HostConfig ─────────────────────────────────────

/// CEF runtime version matching `cef-dll-sys` in `native/web/Cargo.lock`.
pub(crate) const EXPECTED_CEF_VERSION: &str = env!("PYLON_EXPECTED_CEF_VERSION");

fn helper_binary_name() -> &'static str {
    if cfg!(windows) {
        "pylon_web_helper.exe"
    } else {
        "pylon-web-helper"
    }
}

/// Locates the `pylon-web-helper` binary:
/// 1. `PYLON_WEB_HELPER` environment variable,
/// 2. `<exe_dir>/cef/<EXPECTED_CEF_VERSION>/<helper>`, then flat `<exe_dir>/<helper>` and
///    `<exe_dir>/cef/<helper>`,
/// 3. in-tree dev build output (`native/web/target/{release,debug}/`).
pub(crate) fn discover_helper() -> PathBuf {
    let env_override = std::env::var_os("PYLON_WEB_HELPER").map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    let manifest_dir = option_env!("CARGO_MANIFEST_DIR").map(Path::new);
    discover_helper_with(
        env_override.as_deref(),
        exe.as_deref(),
        manifest_dir,
        EXPECTED_CEF_VERSION,
        helper_binary_name(),
    )
}

fn discover_helper_with(
    env_override: Option<&Path>,
    exe_path: Option<&Path>,
    manifest_dir: Option<&Path>,
    expected_cef_version: &str,
    name: &str,
) -> PathBuf {
    if let Some(env_path) = env_override.filter(|p| !p.as_os_str().is_empty()) {
        return env_path.to_path_buf();
    }
    let exe_dir = exe_path.and_then(|p| p.parent());
    if let Some(dir) = exe_dir {
        for candidate in [
            dir.join("cef").join(expected_cef_version).join(name),
            dir.join(name),
            dir.join("cef").join(name),
        ] {
            if candidate.is_file() {
                return candidate;
            }
        }
        // Dev build fallback: walk ancestors looking for `native/web/target/{release,debug}`.
        for ancestor in dir.ancestors() {
            for profile in ["release", "debug"] {
                let dev = ancestor
                    .join("native")
                    .join("web")
                    .join("target")
                    .join(profile)
                    .join(name);
                if dev.is_file() {
                    return dev;
                }
            }
        }
    }
    if let Some(manifest) = manifest_dir {
        let workspace_root = manifest.join("..").join("..").join("web");
        for profile in ["release", "debug"] {
            let dev = workspace_root.join("target").join(profile).join(name);
            if dev.is_file() {
                return dev;
            }
        }
    }
    exe_dir
        .map(|dir| dir.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Reads the system's BCP-47 language tag (e.g. `en-US`) for the helper's `navigator.language`.
pub(crate) fn system_language() -> String {
    #[cfg(target_os = "linux")]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(value) = std::env::var(var)
                && let Some(tag) = parse_posix_locale(&value)
            {
                return tag;
            }
        }
        "en-US".to_owned()
    }
    #[cfg(windows)]
    {
        windows_system_language().unwrap_or_else(|| "en-US".to_owned())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        "en-US".to_owned()
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_posix_locale(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.split(['.', '@']).next().unwrap_or_default();
    if base.is_empty() || base.eq_ignore_ascii_case("c") || base.eq_ignore_ascii_case("posix") {
        return None;
    }
    Some(base.replace('_', "-"))
}

#[cfg(windows)]
fn windows_system_language() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, len: i32) -> i32;
    }
    let mut buf = [0_u16; 85];
    // SAFETY: `buf` has room for `buf.len()` UTF-16 code units including the terminating NUL.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 1 {
        return None;
    }
    let tag = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
    (!tag.trim().is_empty()).then_some(tag)
}

fn build_host_config(data_dir: &Path) -> HostConfig {
    let mut config = HostConfig::new(discover_helper());
    config.idle = HELPER_IDLE_GRACE;
    config.language = system_language();
    if !data_dir.as_os_str().is_empty() {
        let log_dir = data_dir.join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        config.log = Some(log_dir.join("web-helper.log"));
    }
    #[cfg(target_os = "linux")]
    if let Some(cef_libs) = std::env::var_os("CEF_RUNTIME_LIBS").filter(|v| !v.is_empty()) {
        let mut combined = std::ffi::OsString::new();
        if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH").filter(|v| !v.is_empty()) {
            combined.push(existing);
            combined.push(":");
        }
        combined.push(cef_libs);
        config
            .env
            .push((std::ffi::OsString::from("LD_LIBRARY_PATH"), combined));
    }
    config
}

#[cfg(test)]
mod tests;
