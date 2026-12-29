//! Carries out what the model asks for the activity rooms, and tells it what came of that: the
//! requests to the server, the sessions in the rooms, and what those say of themselves.
//!
//! Whatever starts, ends or reads a session does so on the interface's thread; the answers and the
//! sessions' news come to it as [`Heard`]. So an answer whose session is over is seen as such before
//! it starts anything. Nothing here draws a room: a surface gets its room from
//! [`ClientApp::activity_room`] and is told through [`ClientApp::register_activity_surface`] when
//! that is over.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::{Rc, Weak},
    sync::{
        self, Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::Context;
use pylon_activities_api::{
    ActivityCatalogItem, ActivityRest, ActivityRoom, OpenRoomResponse, RestError, RoomConnection,
    RoomId, RoomStatus, RoomTicket,
};
use pylon_activities_core::{
    session_store::{SessionDeps, SessionStore, Subscription, TicketCallback, Timer, TokioDeps},
    transport::{CertHash, RoomSession, SessionEvents, open_room_session},
    watch_together::{NO_ROOM_TEXT, add_video},
};
use pylon_chat_api::{ChatCore, Epoch};
use pylon_client_state::{
    ActivityEffect, ActivityEvent, Outcome,
    activities::{PopoutId, RoomFacts},
};
use tokio::runtime::{Handle, Runtime};

use super::ClientApp;

/// How long the way out may wait for the rooms to be left. A session gives its server a second to
/// answer a leave.
pub(super) const LEAVE_WAIT_LIMIT: Duration = Duration::from_millis(1500);

/// What comes back from the requests and the sessions, from any thread.
pub(super) enum Heard {
    Catalogue {
        req_id: u64,
        result: Result<Vec<ActivityCatalogItem>, RestError>,
    },
    Opened {
        req_id: u64,
        result: Result<OpenRoomResponse, RestError>,
    },
    Ticket {
        req_id: u64,
        room: ActivityRoom,
        result: Result<RoomTicket, RestError>,
    },
    EndFailed {
        room: RoomId,
        error: RestError,
    },
    VideoAdded {
        req_id: u64,
        result: Result<(), String>,
    },
    /// Something about one of the sessions is different.
    SessionsChanged,
}

/// Called on any thread; must not block.
pub(super) type TellActivities = Arc<dyn Fn(Epoch, Heard) + Send + Sync>;

/// Opens a session to a room: `open_room_session`, and a stand-in in tests.
type OpenSession = Arc<
    dyn Fn(&Handle, String, String, Vec<CertHash>, SessionEvents) -> Box<dyn RoomSession>
        + Send
        + Sync,
>;

/// The activity rooms' side of the program. It has the rooms of one session at a time.
pub(super) struct ActivityRuntime {
    tell: TellActivities,
    open: OpenSession,
    /// Made when a server first has something to be asked. The call's own ends with the call core,
    /// which on the way out can be before the rooms are left.
    worker: Option<Runtime>,
    rooms: Option<Rooms>,
    /// Each session holds one until it has ended.
    running: Arc<()>,
    surfaces: Rc<RefCell<Surfaces>>,
    ended: bool,
}

/// The rooms of one session with a server.
struct Rooms {
    epoch: Epoch,
    rest: Arc<dyn ActivityRest>,
    store: SessionStore,
    runtime: Handle,
    /// What the model was last told of each. One it was told nothing of is new to it.
    told: BTreeMap<RoomId, RoomFacts>,
    /// News is on its way to the interface's thread, which will read all there is.
    news: Arc<AtomicBool>,
    _changes: Subscription,
}

struct Deps {
    real: TokioDeps,
    runtime: Handle,
    open: OpenSession,
    /// Not one of its own: whatever holds a room holds this too, for longer than the session.
    running: sync::Weak<()>,
}

impl SessionDeps for Deps {
    fn now_ms(&self) -> i64 {
        self.real.now_ms()
    }

    fn set_timer(&self, after: Duration, run: Box<dyn FnOnce() + Send>) -> Timer {
        self.real.set_timer(after, run)
    }

    fn fetch_ticket(&self, room_id: &RoomId, done: TicketCallback) {
        self.real.fetch_ticket(room_id, done);
    }

    fn open_session(
        &self,
        url: String,
        ticket: String,
        cert_hashes: Vec<CertHash>,
        events: SessionEvents,
    ) -> Box<dyn RoomSession> {
        let running = self.running.upgrade();
        // The session lets go of this once it has reported its end.
        let events: SessionEvents = Box::new(move |event| {
            let _ = &running;
            events(event);
        });
        (self.open)(&self.runtime, url, ticket, cert_hashes, events)
    }
}

impl Rooms {
    fn new(
        epoch: Epoch,
        rest: Arc<dyn ActivityRest>,
        runtime: Handle,
        open: OpenSession,
        running: sync::Weak<()>,
        tell: TellActivities,
    ) -> Self {
        let store = SessionStore::new(Arc::new(Deps {
            real: TokioDeps::new(runtime.clone(), Arc::clone(&rest)),
            runtime: runtime.clone(),
            open,
            running,
        }));
        let news = Arc::new(AtomicBool::new(false));
        let on_its_way = Arc::clone(&news);
        let changes = store.subscribe(move || {
            if !on_its_way.swap(true, Ordering::AcqRel) {
                tell(epoch, Heard::SessionsChanged);
            }
        });
        Self {
            epoch,
            rest,
            store,
            runtime,
            told: BTreeMap::new(),
            news,
            _changes: changes,
        }
    }

    /// What the model does not know yet of the sessions.
    fn changes(&mut self) -> Vec<(RoomId, RoomFacts)> {
        let mut changes = Vec::new();
        for id in self.store.room_ids() {
            let Some(room) = self.store.get(&id) else {
                continue;
            };
            let facts = RoomFacts::from(&room.state_snapshot());
            let told = self.told.entry(id.clone()).or_default();
            if *told != facts {
                told.clone_from(&facts);
                changes.push((id, facts));
            }
        }
        changes
    }
}

fn is_over(status: RoomStatus) -> bool {
    matches!(status, RoomStatus::Closed | RoomStatus::Failed)
}

// ── The surfaces ───────────────────────────────────────────────────────────

type Inactive = Box<dyn FnOnce()>;

#[derive(Default)]
struct Surfaces {
    next: u64,
    waiting: BTreeMap<u64, (RoomId, Inactive)>,
}

/// A surface's place among those that are told of the end of their room. Dropping it ends that.
pub(crate) struct SurfacePlace {
    id: u64,
    surfaces: Weak<RefCell<Surfaces>>,
}

impl Drop for SurfacePlace {
    fn drop(&mut self) {
        if let Some(surfaces) = self.surfaces.upgrade() {
            let waiting = surfaces.borrow_mut().waiting.remove(&self.id);
            // It may let go of anything, this list's other places too.
            drop(waiting);
        }
    }
}

// ── What is done ───────────────────────────────────────────────────────────

impl ActivityRuntime {
    pub(super) fn new(tell: TellActivities) -> Self {
        Self::opening(
            tell,
            Arc::new(|runtime, url, ticket, hashes, events| {
                Box::new(open_room_session(runtime, url, ticket, hashes, events))
            }),
        )
    }

    fn opening(tell: TellActivities, open: OpenSession) -> Self {
        Self {
            tell,
            open,
            worker: None,
            rooms: None,
            running: Arc::new(()),
            surfaces: Rc::default(),
            ended: false,
        }
    }

    fn worker(&mut self) -> Handle {
        let worker = self.worker.get_or_insert_with(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("pylon-rooms")
                .enable_all()
                .build()
                .expect("tokio runtime")
        });
        worker.handle().clone()
    }

    /// Leaves every room of a session that is not the live one any more.
    pub(super) fn follow(&mut self, live: Option<Epoch>) {
        if let Some(rooms) = &self.rooms
            && Some(rooms.epoch) != live
        {
            self.leave_all();
        }
    }

    /// The program ends: every room is left, and nothing is started any more.
    pub(super) fn end(&mut self) {
        self.ended = true;
        self.leave_all();
    }

    /// Whether every session there was has ended, those that were left with their leave sent.
    pub(super) fn has_left(&self) -> bool {
        Arc::strong_count(&self.running) == 1
    }

    fn leave_all(&mut self) {
        let Some(rooms) = self.rooms.take() else {
            return;
        };
        for room in rooms.store.room_ids() {
            rooms.store.release(&room);
            self.room_is_over(&room);
        }
    }

    /// The rooms of the live session, made with the first thing there is to do for them.
    fn rooms_of(&mut self, epoch: Epoch, chat: &dyn ChatCore) -> &mut Rooms {
        self.follow(Some(epoch));
        let runtime = self.worker();
        self.rooms.get_or_insert_with(|| {
            Rooms::new(
                epoch,
                chat.activities(epoch),
                runtime,
                Arc::clone(&self.open),
                Arc::downgrade(&self.running),
                Arc::clone(&self.tell),
            )
        })
    }

    /// Does one effect of the live session. What comes of it is told later.
    fn perform(&mut self, epoch: Epoch, effect: ActivityEffect, chat: &dyn ChatCore) {
        if self.ended {
            return;
        }
        let tell = Arc::clone(&self.tell);
        let rooms = self.rooms_of(epoch, chat);
        match effect {
            ActivityEffect::LoadCatalogue { req_id } => {
                let catalogue = rooms.rest.list_activities();
                rooms.runtime.spawn(async move {
                    let result = catalogue.await;
                    tell(epoch, Heard::Catalogue { req_id, result });
                });
            }
            ActivityEffect::OpenRoom {
                req_id,
                channel,
                activity_id,
            } => {
                let opened = rooms.rest.open_room(&channel, &activity_id);
                rooms.runtime.spawn(async move {
                    let result = opened.await;
                    tell(epoch, Heard::Opened { req_id, result });
                });
            }
            ActivityEffect::JoinRoom { req_id, room } => {
                let ticket = rooms.rest.room_ticket(&room.id);
                rooms.runtime.spawn(async move {
                    let result = ticket.await;
                    tell(
                        epoch,
                        Heard::Ticket {
                            req_id,
                            room,
                            result,
                        },
                    );
                });
            }
            ActivityEffect::LeaveRoom(room) => {
                rooms.store.release(&room);
                rooms.told.remove(&room);
                self.room_is_over(&room);
            }
            ActivityEffect::EndRoom(room) => {
                let ended = rooms.rest.end_room(&room);
                rooms.runtime.spawn(async move {
                    if let Err(error) = ended.await {
                        tell(epoch, Heard::EndFailed { room, error });
                    }
                });
            }
            ActivityEffect::SyncRooms(list) => rooms.store.sync_rooms(&list),
            ActivityEffect::AddVideo {
                req_id,
                room,
                video_id,
                title,
            } => {
                let room = rooms.store.get(&room);
                rooms.runtime.spawn(async move {
                    let result = match room {
                        Some(room) => add_video(&*room, &video_id, title.as_deref()).await,
                        None => Err(NO_ROOM_TEXT.to_owned()),
                    };
                    tell(epoch, Heard::VideoAdded { req_id, result });
                });
            }
            // It is the program's, which has the windows.
            ActivityEffect::FocusPopout(_) => {}
        }
    }

    /// What the model is to be told, in order. An answer for a session that is over starts nothing.
    fn hear(&mut self, epoch: Epoch, heard: Heard) -> Vec<ActivityEvent> {
        let Some(rooms) = self.rooms.as_mut().filter(|rooms| rooms.epoch == epoch) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        match heard {
            Heard::Catalogue { req_id, result } => {
                if let Err(error) = &result {
                    tracing::warn!(%error, "the server's activities could not be listed");
                }
                let result = result.map_err(Into::into);
                events.push(ActivityEvent::Catalogue { req_id, result });
            }
            Heard::Opened { req_id, result } => {
                let result = result.map_err(Into::into).map(|opened| {
                    rooms.store.join(opened.room.clone(), opened.ticket);
                    opened.room
                });
                events.push(ActivityEvent::Opened { req_id, result });
            }
            Heard::Ticket {
                req_id,
                room,
                result,
            } => {
                let id = room.id.clone();
                let result = result.map_err(Into::into).map(|ticket| {
                    rooms.store.join(room, ticket);
                });
                events.push(ActivityEvent::Joined {
                    req_id,
                    room: id,
                    result,
                });
            }
            Heard::EndFailed { room, error } => events.push(ActivityEvent::EndFailed {
                room,
                error: error.into(),
            }),
            Heard::VideoAdded { req_id, result } => {
                events.push(ActivityEvent::VideoAdded { req_id, result });
            }
            // Before they are read, so that what changes from here on is told again.
            Heard::SessionsChanged => rooms.news.store(false, Ordering::Release),
        }
        // After the answer: the model knows a room only once it was told that it is in it.
        for (room, facts) in rooms.changes() {
            if is_over(facts.status) {
                self.room_is_over(&room);
            }
            events.push(ActivityEvent::Session { room, facts });
        }
        events
    }

    fn room(&self, room: &RoomId) -> Option<Arc<dyn RoomConnection>> {
        let room = self.rooms.as_ref()?.store.get(room)?;
        Some(room)
    }

    fn register_surface(
        &mut self,
        room: &RoomId,
        inactive: impl FnOnce() + 'static,
    ) -> SurfacePlace {
        let id = {
            let mut surfaces = self.surfaces.borrow_mut();
            surfaces.next += 1;
            let id = surfaces.next;
            let waiting = (room.clone(), Box::new(inactive) as Inactive);
            surfaces.waiting.insert(id, waiting);
            id
        };
        let open = self.room(room);
        if open.is_none_or(|room| is_over(room.state_snapshot().status)) {
            self.room_is_over(room);
        }
        SurfacePlace {
            id,
            surfaces: Rc::downgrade(&self.surfaces),
        }
    }

    /// Tells the room's surfaces, each once.
    fn room_is_over(&self, room: &RoomId) {
        let told: Vec<_> = {
            let mut surfaces = self.surfaces.borrow_mut();
            let of_room = surfaces.waiting.extract_if(.., |_, (of, _)| of == room);
            of_room.map(|(_, (_, inactive))| inactive).collect()
        };
        for inactive in told {
            inactive();
        }
    }
}

impl Drop for ActivityRuntime {
    fn drop(&mut self) {
        // A name that is being looked up would hold up the way out.
        if let Some(worker) = self.worker.take() {
            worker.shutdown_background();
        }
    }
}

impl ClientApp {
    /// Brings the rooms in step with the session there is now, and does what was asked for them.
    pub(super) fn carry_out_activities(&mut self, effects: Vec<(Epoch, ActivityEffect)>) {
        let live = self.model.chat.messages.epoch();
        // This leaves all rooms of an earlier session, whatever else was asked for them.
        self.activities.follow(live);
        for (epoch, effect) in effects {
            if Some(epoch) != live {
                continue;
            }
            if let ActivityEffect::FocusPopout(popout) = effect {
                self.focus_popout_window(popout);
            } else if let Some(chat) = &self.chat {
                self.activities.perform(epoch, effect, &**chat);
            }
        }
    }

    /// Brings the window of a popped-out activity or video to the front, once all of this change is
    /// carried out.
    fn focus_popout_window(&mut self, popout: PopoutId) {
        self.popouts.ask_focus(popout);
    }

    pub(super) fn hear_activities(&mut self, epoch: Epoch, heard: Heard, now: Instant) -> Outcome {
        let mut outcome = Outcome::default();
        for event in self.activities.hear(epoch, heard) {
            outcome.then(self.model.activity_event(epoch, event, now));
        }
        self.noted(outcome)
    }

    /// The session of a room we are in, for whatever draws it.
    #[allow(dead_code)] // Called by the surface that draws a room.
    pub(crate) fn activity_room(&self, room: &RoomId) -> Option<Arc<dyn RoomConnection>> {
        self.activities.room(room)
    }

    /// Has `inactive` called once, on this thread, when the room is closed, cannot be joined or is
    /// left: at once if that is so already. It is called in the middle of a change of this program,
    /// so it must not use it.
    #[allow(dead_code)] // Called by the surface that draws a room.
    pub(crate) fn register_activity_surface(
        &mut self,
        room: &RoomId,
        inactive: impl FnOnce() + 'static,
    ) -> SurfacePlace {
        self.activities.register_surface(room, inactive)
    }

    /// The room's player can be heard, or not any more.
    #[allow(dead_code)] // Called by the surface that draws a room.
    pub(crate) fn activity_audible(&mut self, room: &RoomId, on: bool, cx: &mut Context<Self>) {
        let room = room.clone();
        self.surface_says(ActivityEvent::Audible { room, on }, cx);
    }

    /// The room's view wants to fill its window, or not any more.
    #[allow(dead_code)] // Called by the surface that draws a room.
    pub(crate) fn activity_fullscreen(&mut self, room: &RoomId, on: bool, cx: &mut Context<Self>) {
        let room = room.clone();
        self.surface_says(ActivityEvent::Fullscreen { room, on }, cx);
    }

    fn surface_says(&mut self, event: ActivityEvent, cx: &mut Context<Self>) {
        let Some(epoch) = self.model.chat.messages.epoch() else {
            return;
        };
        let outcome = self.model.activity_event(epoch, event, Instant::now());
        self.finish_outcome(outcome, cx);
    }
}

#[cfg(all(test, feature = "live"))]
mod live;
#[cfg(test)]
mod tests;
