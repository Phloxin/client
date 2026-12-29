//! One controller per room this client is in, outside the views, so that switching tabs or moving
//! one elsewhere keeps the session. A controller owns the room session, reconnects one that drops
//! while its room is listed, and keeps what a view needs to catch up: the room's state and the
//! state log (the last snapshot and every delta after it).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use pylon_activities_api::{
    ActionReply, ActionSendResult, ActivityRest, ActivityRoom, ClientId, ROOMS_PROTOCOL_VERSION,
    RestError, RoomAttachment, RoomConnection, RoomControllerState, RoomFailure, RoomId,
    RoomStatus, RoomTicket, RoomViewSink, StateFrame, StateKind, ViewId,
    frames::{MAX_CONTROL_BODY, encode_action},
    rooms::find_room,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::runtime::Handle;

use crate::{
    transport::{CertHash, RoomSession, SessionEvent, SessionEvents, open_room_session},
    view_calls::{RoomKey, ViewCall, wait_for_call},
};

const RECONNECT_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// A connect attempt that has not reached `joined` by then counts as a drop.
pub const JOIN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the `attempt`th reconnect since the last join waits, from 0.
pub fn reconnect_delay(attempt: usize) -> Duration {
    RECONNECT_DELAYS[attempt.min(RECONNECT_DELAYS.len() - 1)]
}

/// The session's URL: the ticket's `url` with the protocol version as its `v`. None when it is not
/// an https URL.
pub fn session_url(url: &str) -> Option<String> {
    let url = url.split('#').next()?;
    let scheme = url.get(..8)?;
    let host = url[8..].split(['/', '?']).next()?;
    if !scheme.eq_ignore_ascii_case("https://")
        || host.is_empty()
        || url.contains(|c: char| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let version = format!("v={ROOMS_PROTOCOL_VERSION}");
    // A `v` already there is replaced where it stands.
    let mut params = Vec::new();
    let mut placed = false;
    for param in query.split('&').filter(|param| !param.is_empty()) {
        if param.split('=').next() != Some("v") {
            params.push(param);
        } else if !placed {
            params.push(&version);
            placed = true;
        }
    }
    if !placed {
        params.push(&version);
    }
    Some(format!("{base}?{}", params.join("&")))
}

/// The ticket's certificate hashes, 64 hex characters each, as bytes. Anything else is skipped.
pub fn certificate_hashes(list: &[String]) -> Vec<CertHash> {
    list.iter()
        .filter_map(|hex| certificate_hash(hex))
        .collect()
}

fn certificate_hash(hex: &str) -> Option<CertHash> {
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
        .collect::<Option<_>>()?;
    if digits.len() != 64 {
        return None;
    }
    let mut hash = CertHash::default();
    for (byte, [high, low]) in hash.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = high << 4 | low;
    }
    Some(hash)
}

/// A timer that has been set. Dropping it cancels it.
pub struct Timer(Option<Box<dyn FnOnce() + Send>>);

impl Timer {
    pub fn new(cancel: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(cancel)))
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            cancel();
        }
    }
}

pub type TicketCallback = Box<dyn FnOnce(Result<RoomTicket, RestError>) + Send>;

/// What the store needs from outside: the clock, timers, tickets and sessions. No call blocks, and
/// `set_timer` and `open_session` run nothing of what they were given before they return.
pub trait SessionDeps: Send + Sync {
    /// This machine's clock, in milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;
    fn set_timer(&self, after: Duration, run: Box<dyn FnOnce() + Send>) -> Timer;
    /// Asks the server for a new ticket for the room.
    fn fetch_ticket(&self, room_id: &RoomId, done: TicketCallback);
    fn open_session(
        &self,
        url: String,
        ticket: String,
        cert_hashes: Vec<CertHash>,
        events: SessionEvents,
    ) -> Box<dyn RoomSession>;
}

/// The running client's: real time, WebTransport, and tickets from the REST client given.
pub struct TokioDeps {
    runtime: Handle,
    rest: Arc<dyn ActivityRest>,
}

impl TokioDeps {
    pub fn new(runtime: Handle, rest: Arc<dyn ActivityRest>) -> Self {
        Self { runtime, rest }
    }
}

impl SessionDeps for TokioDeps {
    fn now_ms(&self) -> i64 {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        since.map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(0))
    }

    fn set_timer(&self, after: Duration, run: Box<dyn FnOnce() + Send>) -> Timer {
        let task = self.runtime.spawn(async move {
            tokio::time::sleep(after).await;
            run();
        });
        Timer::new(move || task.abort())
    }

    fn fetch_ticket(&self, room_id: &RoomId, done: TicketCallback) {
        let ticket = self.rest.room_ticket(room_id);
        self.runtime.spawn(async move { done(ticket.await) });
    }

    fn open_session(
        &self,
        url: String,
        ticket: String,
        cert_hashes: Vec<CertHash>,
        events: SessionEvents,
    ) -> Box<dyn RoomSession> {
        Box::new(open_room_session(
            &self.runtime,
            url,
            ticket,
            cert_hashes,
            events,
        ))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Session {
    /// Tells its events from those of an earlier session.
    id: u64,
    /// Whether this client is in the room through it.
    joined: bool,
    link: Box<dyn RoomSession>,
}

/// Something a view or the store is to hear.
enum Delivery {
    State(Vec<ViewId>, StateFrame),
    Volatile(Vec<ViewId>, Vec<u8>),
    Reply(ViewId, ActionReply),
    Status(Vec<ViewId>, Box<RoomControllerState>),
    Changed,
}

struct Pending {
    view_id: ViewId,
    ui_id: u32,
}

struct Inner {
    state: RoomControllerState,
    log: Vec<StateFrame>,
    session: Option<Session>,
    next_session_id: u64,
    /// Reconnects since the last join.
    attempt: usize,
    /// The timers, each with the number its callback has to name: a timer can go off while it is
    /// being cancelled.
    retry_timer: Option<(u64, Timer)>,
    join_timer: Option<(u64, Timer)>,
    next_timer: u64,
    /// Whether the room has been seen in the room list. The list can lag the answer to opening the
    /// room, so a room not seen yet is not taken as gone.
    seen_listed: bool,
    listed: bool,
    disposed: bool,
    next_wire_id: u32,
    next_view_id: u64,
    /// Wire action id -> the view, and the id it chose.
    pending: BTreeMap<u32, Pending>,
    views: BTreeMap<ViewId, Arc<dyn RoomViewSink>>,
    /// What is still to be told, in order. It is told without the lock held, by one thread at a
    /// time, so that a view hears things in order and may use the room again from a call.
    deliveries: VecDeque<Delivery>,
    delivering: bool,
}

struct Shared {
    room_id: RoomId,
    activity_id: String,
    deps: Arc<dyn SessionDeps>,
    on_change: Box<dyn Fn() + Send + Sync>,
    inner: Mutex<Inner>,
    this: Weak<Shared>,
}

/// One room this client is in, or was until it closed.
pub struct RoomController(Arc<Shared>);

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Control {
    Joined {
        you: ClientId,
        creator: ClientId,
        #[serde(default)]
        clients: Vec<ClientId>,
        now_ms: i64,
    },
    Ok {
        id: u32,
        generation: u32,
    },
    Rejected {
        id: u32,
        reason: String,
    },
    Clients {
        #[serde(default)]
        clients: Vec<ClientId>,
    },
    Closed {
        reason: Option<String>,
    },
}

impl Inner {
    fn over(&self) -> bool {
        matches!(self.state.status, RoomStatus::Closed | RoomStatus::Failed)
    }

    fn all_views(&self) -> Vec<ViewId> {
        self.views.keys().copied().collect()
    }

    /// Changes the state and tells everyone.
    fn set(&mut self, change: impl FnOnce(&mut RoomControllerState)) {
        change(&mut self.state);
        let status = Delivery::Status(self.all_views(), Box::new(self.state.clone()));
        self.deliveries.extend([status, Delivery::Changed]);
    }

    fn close_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.link.close();
        }
    }

    /// In-flight actions will get no reply from a session that is gone.
    fn reject_pending(&mut self) {
        for (_, Pending { view_id, ui_id }) in std::mem::take(&mut self.pending) {
            let reply = ActionReply::Rejected {
                id: ui_id,
                reason: ActionSendResult::NotConnected.as_str().to_owned(),
            };
            self.deliveries.push_back(Delivery::Reply(view_id, reply));
        }
    }

    fn finish(&mut self, change: impl FnOnce(&mut RoomControllerState)) {
        self.retry_timer = None;
        self.join_timer = None;
        self.reject_pending();
        self.set(change);
    }

    fn fail(&mut self, failure: RoomFailure) {
        self.close_session();
        self.finish(|state| {
            state.status = RoomStatus::Failed;
            state.failure = Some(failure);
        });
    }

    /// The room is gone. A session in the room stays, so that a `closed` frame can still say why.
    fn gone(&mut self) {
        if self.over() {
            return;
        }
        if !self.session.as_ref().is_some_and(|session| session.joined) {
            self.close_session();
        }
        self.finish(|state| {
            state.status = RoomStatus::Closed;
            state.close_reason = None;
        });
    }

    fn timer_number(&mut self) -> u64 {
        self.next_timer += 1;
        self.next_timer
    }
}

/// Whoever is telling a room's views. Dropped by a panic, it lets the next one take over.
struct Delivering<'a>(&'a Shared);

impl Drop for Delivering<'_> {
    fn drop(&mut self) {
        lock(&self.0.inner).delivering = false;
    }
}

impl Shared {
    /// Runs `change` under the lock, then tells what it left to be told.
    fn with<R>(&self, change: impl FnOnce(&mut Inner) -> R) -> R {
        let result = change(&mut lock(&self.inner));
        self.deliver();
        result
    }

    /// Tells what is waiting to be told. If someone is at it already, they get to it.
    fn deliver(&self) {
        {
            let mut inner = lock(&self.inner);
            if inner.delivering {
                return;
            }
            inner.delivering = true;
        }
        let delivering = Delivering(self);
        loop {
            let delivery = {
                let mut inner = lock(&self.inner);
                let Some(delivery) = inner.deliveries.pop_front() else {
                    // Under the same lock, so that nothing queued from here on is left lying.
                    inner.delivering = false;
                    std::mem::forget(delivering);
                    return;
                };
                delivery
            };
            match delivery {
                Delivery::State(to, frame) => self.tell(&to, |sink| sink.on_state(frame.clone())),
                Delivery::Volatile(to, payload) => {
                    self.tell(&to, |sink| sink.on_volatile(&payload))
                }
                Delivery::Reply(to, reply) => self.tell(&[to], |sink| sink.on_reply(reply.clone())),
                Delivery::Status(to, state) => {
                    self.tell(&to, |sink| sink.on_status((*state).clone()));
                }
                Delivery::Changed => (self.on_change)(),
            }
        }
    }

    /// Makes `call` to each of the views that is attached when its turn comes. One that panics is
    /// detached, and the others are told as if it had not.
    fn tell(&self, views: &[ViewId], call: impl Fn(&dyn RoomViewSink)) {
        for &view_id in views {
            let (sink, in_call) = {
                let inner = lock(&self.inner);
                let Some(sink) = inner.views.get(&view_id).cloned() else {
                    continue;
                };
                // Begun under the lock: whoever detaches the view after this finds the call.
                (sink, ViewCall::begin(self.key(), view_id))
            };
            // The sink goes in with the call: a view detached meanwhile ends in here, before its
            // detach returns.
            let told = catch_unwind(AssertUnwindSafe(|| {
                let sink = sink;
                call(&*sink);
            }));
            if told.is_err() {
                // It can break again as it goes.
                let _ = catch_unwind(AssertUnwindSafe(|| self.remove_view(view_id)));
            }
            drop(in_call);
        }
    }

    fn key(&self) -> RoomKey {
        std::ptr::from_ref(self).addr()
    }

    fn remove_view(&self, view_id: ViewId) {
        let mut inner = lock(&self.inner);
        let view = inner.views.remove(&view_id);
        inner
            .pending
            .retain(|_, pending| pending.view_id != view_id);
        drop(inner);
        // A view may do anything as it goes, so not under the lock.
        drop(view);
    }

    /// The session dropped, or never joined: open another after a while.
    fn drop_session(&self, inner: &mut Inner) {
        inner.close_session();
        inner.retry_timer = None;
        inner.join_timer = None;
        inner.reject_pending();
        if inner.disposed || inner.over() {
            return;
        }
        if inner.seen_listed && !inner.listed {
            return inner.gone();
        }
        inner.set(|state| state.status = RoomStatus::Reconnecting);
        let delay = reconnect_delay(inner.attempt);
        inner.attempt += 1;
        let number = inner.timer_number();
        let this = self.this.clone();
        let retry = move || {
            if let Some(shared) = this.upgrade() {
                shared.retry(number);
            }
        };
        inner.retry_timer = Some((number, self.deps.set_timer(delay, Box::new(retry))));
    }

    fn retry(&self, timer: u64) {
        let due = {
            let mut inner = lock(&self.inner);
            let due = inner
                .retry_timer
                .take_if(|(number, _)| *number == timer)
                .is_some();
            due && !inner.disposed && !inner.over()
        };
        if !due {
            return;
        }
        let this = self.this.clone();
        let done = move |ticket| {
            if let Some(shared) = this.upgrade() {
                shared.with(|inner| shared.ticket_came(inner, ticket));
            }
        };
        self.deps.fetch_ticket(&self.room_id, Box::new(done));
    }

    fn ticket_came(&self, inner: &mut Inner, ticket: Result<RoomTicket, RestError>) {
        if inner.disposed || inner.over() {
            return;
        }
        match ticket {
            Ok(ticket) => self.connect(inner, ticket),
            Err(error) if error.code.as_deref() == Some("room_not_found") => inner.gone(),
            Err(_) => self.drop_session(inner),
        }
    }

    fn connect(&self, inner: &mut Inner, ticket: RoomTicket) {
        let Some(url) = ticket.url.as_deref().and_then(session_url) else {
            return inner.fail(RoomFailure::NoEndpoint);
        };
        inner.next_session_id += 1;
        let id = inner.next_session_id;
        let this = self.this.clone();
        let events: SessionEvents = Box::new(move |event| {
            if let Some(shared) = this.upgrade() {
                shared.with(|inner| shared.session_event(inner, id, event));
            }
        });
        let hashes = certificate_hashes(&ticket.cert_hashes);
        inner.session = Some(Session {
            id,
            joined: false,
            link: self.deps.open_session(url, ticket.ticket, hashes, events),
        });

        let number = inner.timer_number();
        let this = self.this.clone();
        let too_late = move || {
            if let Some(shared) = this.upgrade() {
                shared.with(|inner| {
                    let due = inner.join_timer.take_if(|(timer, _)| *timer == number);
                    if due.is_some() {
                        shared.drop_session(inner);
                    }
                });
            }
        };
        let timer = self.deps.set_timer(JOIN_TIMEOUT, Box::new(too_late));
        inner.join_timer = Some((number, timer));
    }

    fn session_event(&self, inner: &mut Inner, id: u64, event: SessionEvent) {
        if inner
            .session
            .as_ref()
            .is_none_or(|current| current.id != id)
        {
            return;
        }
        match event {
            SessionEvent::Control(message) => self.control(inner, message),
            SessionEvent::State(frame) => {
                if frame.kind == StateKind::Snapshot {
                    inner.log.clear();
                }
                inner.log.push(frame.clone());
                let state = Delivery::State(inner.all_views(), frame);
                inner.deliveries.push_back(state);
            }
            SessionEvent::Volatile(payload) => {
                let volatile = Delivery::Volatile(inner.all_views(), payload);
                inner.deliveries.push_back(volatile);
            }
            SessionEvent::End(_) => {
                inner.session = None;
                self.drop_session(inner);
            }
        }
    }

    /// A control frame. One this client does not know is ignored.
    fn control(&self, inner: &mut Inner, message: Map<String, Value>) {
        let Ok(message) = Control::deserialize(Value::Object(message)) else {
            return;
        };
        match message {
            Control::Joined {
                you,
                creator,
                clients,
                now_ms,
            } => {
                inner.join_timer = None;
                inner.attempt = 0;
                if let Some(session) = &mut inner.session {
                    session.joined = true;
                }
                let clock_offset_ms = now_ms.saturating_sub(self.deps.now_ms());
                inner.set(|state| {
                    state.status = RoomStatus::Joined;
                    state.you = Some(you);
                    state.creator = Some(creator);
                    state.clients = clients;
                    state.clock_offset_ms = clock_offset_ms;
                    state.joined_once = true;
                });
            }
            Control::Ok { id, generation } => {
                if let Some(Pending { view_id, ui_id }) = inner.pending.remove(&id) {
                    let reply = ActionReply::Ok {
                        id: ui_id,
                        generation,
                    };
                    inner.deliveries.push_back(Delivery::Reply(view_id, reply));
                }
            }
            Control::Rejected { id, reason } => {
                if let Some(Pending { view_id, ui_id }) = inner.pending.remove(&id) {
                    let reply = ActionReply::Rejected { id: ui_id, reason };
                    inner.deliveries.push_back(Delivery::Reply(view_id, reply));
                }
            }
            Control::Clients { clients } => inner.set(|state| state.clients = clients),
            Control::Closed { reason } => {
                // A room already taken as gone keeps its place, but learns why. There is nothing
                // to leave any more.
                if let Some(session) = &mut inner.session {
                    session.joined = false;
                }
                if inner.state.status != RoomStatus::Failed {
                    inner.finish(|state| {
                        state.status = RoomStatus::Closed;
                        state.close_reason = reason;
                    });
                }
            }
        }
    }
}

impl RoomController {
    fn new(
        room: ActivityRoom,
        listed: bool,
        deps: Arc<dyn SessionDeps>,
        on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        let inner = Inner {
            state: RoomControllerState {
                room: room.clone(),
                status: RoomStatus::Connecting,
                you: None,
                creator: None,
                clients: Vec::new(),
                clock_offset_ms: 0,
                close_reason: None,
                failure: None,
                busy: false,
                joined_once: false,
            },
            log: Vec::new(),
            session: None,
            next_session_id: 0,
            attempt: 0,
            retry_timer: None,
            join_timer: None,
            next_timer: 0,
            seen_listed: listed,
            listed,
            disposed: false,
            next_wire_id: 1,
            next_view_id: 1,
            pending: BTreeMap::new(),
            views: BTreeMap::new(),
            deliveries: VecDeque::new(),
            delivering: false,
        };
        Self(Arc::new_cyclic(|this| Shared {
            room_id: room.id,
            activity_id: room.activity_id,
            deps,
            on_change,
            inner: Mutex::new(inner),
            this: this.clone(),
        }))
    }

    /// The room can have gone, or been left, since the controller was made.
    fn start(&self, ticket: RoomTicket) {
        self.0.with(|inner| {
            if !inner.disposed && !inner.over() {
                self.0.connect(inner, ticket);
            }
        });
    }

    /// The room as the room list has it now, or None when it is not in the list. Nobody is told
    /// before the next `deliver`.
    fn sync_room(&self, listed: Option<&ActivityRoom>) {
        let mut inner = lock(&self.0.inner);
        inner.listed = listed.is_some();
        match listed {
            Some(room) => {
                inner.seen_listed = true;
                if inner.state.room != *room {
                    inner.set(|state| state.room = room.clone());
                }
            }
            None if inner.seen_listed => inner.gone(),
            None => {}
        }
    }

    /// Leaves, when the session is in the room, and closes for good. Nobody is told anything more
    /// once this has returned; it waits for a view's call as `RoomAttachment::detach` does.
    fn dispose(&self) {
        let mut inner = lock(&self.0.inner);
        inner.disposed = true;
        inner.retry_timer = None;
        inner.join_timer = None;
        inner.pending.clear();
        inner.deliveries.clear();
        let views = std::mem::take(&mut inner.views);
        if let Some(session) = inner.session.take() {
            if session.joined {
                session.link.leave();
            } else {
                session.link.close();
            }
        }
        drop(inner);
        // A view may do anything as it goes, so not under the lock.
        drop(views);
        wait_for_call(self.0.key(), None);
    }
}

impl RoomConnection for RoomController {
    fn room_id(&self) -> &RoomId {
        &self.0.room_id
    }

    fn activity_id(&self) -> &str {
        &self.0.activity_id
    }

    fn state_snapshot(&self) -> RoomControllerState {
        lock(&self.0.inner).state.clone()
    }

    fn state_log(&self) -> Vec<StateFrame> {
        lock(&self.0.inner).log.clone()
    }

    fn attach(&self, sink: Box<dyn RoomViewSink>) -> RoomAttachment {
        let (view_id, refused) = self.0.with(|inner| {
            let view_id = ViewId(inner.next_view_id);
            inner.next_view_id += 1;
            // A room that was left keeps no views.
            if inner.disposed {
                return (view_id, Some(sink));
            }
            inner.views.insert(view_id, Arc::from(sink));
            let status = Delivery::Status(vec![view_id], Box::new(inner.state.clone()));
            inner.deliveries.push_back(status);
            let log = inner.log.iter().cloned();
            let replay = log.map(|frame| Delivery::State(vec![view_id], frame));
            inner.deliveries.extend(replay);
            (view_id, None)
        });
        // It may do anything as it goes, so not under the lock.
        drop(refused);
        let shared = self.0.this.clone();
        RoomAttachment::new(view_id, move || {
            if let Some(shared) = shared.upgrade() {
                shared.remove_view(view_id);
                wait_for_call(shared.key(), Some(view_id));
            }
        })
    }

    fn send_action(&self, view_id: ViewId, ui_id: u32, data: Value) -> ActionSendResult {
        let mut inner = lock(&self.0.inner);
        let wire_id = inner.next_wire_id;
        let joined = inner.state.status == RoomStatus::Joined;
        let Some(session) = inner.session.as_ref().filter(|_| joined) else {
            return ActionSendResult::NotConnected;
        };
        let Some(action) = encode_action(wire_id, &data) else {
            return ActionSendResult::Invalid;
        };
        if action.body > MAX_CONTROL_BODY {
            return ActionSendResult::TooLarge;
        }
        session.link.send(action.frame);
        inner.next_wire_id = wire_id.checked_add(1).unwrap_or(1);
        inner.pending.insert(wire_id, Pending { view_id, ui_id });
        ActionSendResult::Sent
    }

    fn send_input(&self, payload: Vec<u8>) -> bool {
        let inner = lock(&self.0.inner);
        let joined = inner.state.status == RoomStatus::Joined;
        let Some(session) = inner.session.as_ref().filter(|_| joined) else {
            return false;
        };
        session.link.send_datagram(&payload);
        true
    }

    fn set_busy(&self, busy: bool) {
        self.0.with(|inner| {
            if inner.state.busy != busy {
                inner.set(|state| state.busy = busy);
            }
        });
    }
}

type Listener = Arc<dyn Fn() + Send + Sync>;

struct StoreShared {
    deps: Arc<dyn SessionDeps>,
    inner: Mutex<StoreInner>,
    version: AtomicU64,
    listeners: Mutex<HashMap<u64, Listener>>,
}

struct StoreInner {
    /// In the order they were joined.
    controllers: Vec<Arc<RoomController>>,
    rooms: Vec<ActivityRoom>,
}

impl StoreShared {
    fn changed(&self) {
        self.version.fetch_add(1, Ordering::AcqRel);
        let listeners: Vec<_> = lock(&self.listeners).values().cloned().collect();
        for listener in listeners {
            // One that panics is no reason for the others to miss the change.
            let _ = catch_unwind(AssertUnwindSafe(|| listener()));
        }
    }
}

/// Every room this client is in. Dropping it closes their sessions without leaving the rooms.
pub struct SessionStore(Arc<StoreShared>);

/// A listener's place in the store. Dropping it ends it.
pub struct Subscription {
    id: u64,
    store: Weak<StoreShared>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(store) = self.store.upgrade() {
            let listener = lock(&store.listeners).remove(&self.id);
            drop(listener);
        }
    }
}

impl SessionStore {
    pub fn new(deps: Arc<dyn SessionDeps>) -> Self {
        Self(Arc::new(StoreShared {
            deps,
            inner: Mutex::new(StoreInner {
                controllers: Vec::new(),
                rooms: Vec::new(),
            }),
            version: AtomicU64::new(0),
            listeners: Mutex::default(),
        }))
    }

    pub fn get(&self, room_id: &RoomId) -> Option<Arc<RoomController>> {
        let inner = lock(&self.0.inner);
        let mut controllers = inner.controllers.iter();
        controllers.find(|c| c.room_id() == room_id).cloned()
    }

    pub fn room_ids(&self) -> Vec<RoomId> {
        let inner = lock(&self.0.inner);
        let controllers = inner.controllers.iter();
        controllers.map(|c| c.room_id().clone()).collect()
    }

    /// Starts a session for `room` with the ticket from opening it or from a ticket request. A
    /// room that already has one keeps it.
    pub fn join(&self, room: ActivityRoom, ticket: RoomTicket) -> Arc<RoomController> {
        let controller = {
            let mut inner = lock(&self.0.inner);
            let mut controllers = inner.controllers.iter();
            if let Some(existing) = controllers.find(|c| *c.room_id() == room.id) {
                return existing.clone();
            }
            let listed = find_room(&inner.rooms, &room.id).cloned();
            let is_listed = listed.is_some();
            let store = Arc::downgrade(&self.0);
            let controller = Arc::new(RoomController::new(
                listed.unwrap_or(room),
                is_listed,
                self.0.deps.clone(),
                Box::new(move || {
                    if let Some(store) = store.upgrade() {
                        store.changed();
                    }
                }),
            ));
            inner.controllers.push(controller.clone());
            controller
        };
        controller.start(ticket);
        self.0.changed();
        controller
    }

    /// The room's last tab is gone: leave it. Its views hear nothing once this has returned; it
    /// waits for one's call as `RoomAttachment::detach` does.
    pub fn release(&self, room_id: &RoomId) {
        let controller = {
            let mut inner = lock(&self.0.inner);
            let at = inner
                .controllers
                .iter()
                .position(|c| c.room_id() == room_id);
            at.map(|at| inner.controllers.remove(at))
        };
        if let Some(controller) = controller {
            controller.dispose();
            self.0.changed();
        }
    }

    /// The room list changed: rooms no longer in it are over. Of two calls at once one is applied
    /// to every room before the other.
    pub fn sync_rooms(&self, rooms: &[ActivityRoom]) {
        let controllers = {
            let mut inner = lock(&self.0.inner);
            inner.rooms = rooms.to_vec();
            for controller in &inner.controllers {
                controller.sync_room(find_room(rooms, controller.room_id()));
            }
            inner.controllers.clone()
        };
        // Views and listeners may use the store, so not under its lock.
        for controller in controllers {
            controller.0.deliver();
        }
    }

    /// Calls `listener` on every change of any room, from any thread. It must return at once.
    pub fn subscribe(&self, listener: impl Fn() + Send + Sync + 'static) -> Subscription {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        lock(&self.0.listeners).insert(id, Arc::new(listener));
        Subscription {
            id,
            store: Arc::downgrade(&self.0),
        }
    }

    /// Moves on every change of any room.
    pub fn version(&self) -> u64 {
        self.0.version.load(Ordering::Acquire)
    }
}

#[cfg(test)]
#[path = "session_store_tests.rs"]
mod tests;
