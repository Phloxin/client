use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32},
        mpsc,
    },
    thread,
    time::Instant,
};

use pylon_activities_api::{frames::decode_control, rooms::rooms_from_ready};
use serde_json::json;

use super::*;

/// Longer than anything here takes, so that a hang fails the test.
const PATIENCE: Duration = Duration::from_secs(10);

/// Long enough to see that something has not happened.
const A_WHILE: Duration = Duration::from_millis(100);

const FIRST_URL: &str = "https://rooms.example:9876/rooms/r1";

struct FakeSession {
    url: String,
    ticket: String,
    cert_hashes: Vec<CertHash>,
    events: SessionEvents,
    sent: Mutex<Vec<Value>>,
    datagrams: Mutex<Vec<Vec<u8>>>,
    left: AtomicBool,
    closed: AtomicBool,
}

impl FakeSession {
    fn event(&self, event: SessionEvent) {
        (self.events)(event);
    }

    fn control(&self, message: Value) {
        let Value::Object(message) = message else {
            panic!("a control frame is an object");
        };
        self.event(SessionEvent::Control(message));
    }

    fn joined(&self) {
        self.control(json!({
            "t": "joined", "you": "2", "creator": "1", "clients": ["1", "2"], "now_ms": 1_000_500
        }));
    }

    fn state(&self, kind: StateKind, generation: u32) {
        let payload = Arc::from([generation as u8]);
        self.event(SessionEvent::State(StateFrame {
            kind,
            generation,
            payload,
        }));
    }

    fn end(&self) {
        self.event(SessionEvent::End(None));
    }

    fn sent(&self) -> Vec<Value> {
        lock(&self.sent).clone()
    }

    fn left(&self) -> bool {
        self.left.load(Ordering::Relaxed)
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

struct Link(Arc<FakeSession>);

impl RoomSession for Link {
    fn send(&self, frame: Vec<u8>) {
        let message = decode_control(&frame[4..]).unwrap();
        lock(&self.0.sent).push(Value::Object(message));
    }

    fn send_datagram(&self, payload: &[u8]) {
        lock(&self.0.datagrams).push(payload.to_vec());
    }

    fn leave(&self) {
        self.0.left.store(true, Ordering::Relaxed);
    }

    fn close(&self) {
        self.0.closed.store(true, Ordering::Relaxed);
    }
}

type Run = Box<dyn FnOnce() + Send>;

/// What is due, by time and then by the order it was set in.
#[derive(Default)]
struct World {
    clock: i64,
    timers: BTreeMap<(i64, u64), Run>,
    next_timer: u64,
    sessions: Vec<Arc<FakeSession>>,
    tickets: VecDeque<Result<RoomTicket, RestError>>,
    ticket_calls: Vec<String>,
    /// Whether tickets are kept on their way, in `on_the_way`, rather than given at once.
    hold_tickets: bool,
    on_the_way: Vec<TicketCallback>,
}

/// The store's outside: a clock moved by hand, sessions that record what they were sent, and a
/// queue of tickets.
#[derive(Clone, Default)]
struct FakeDeps(Arc<Mutex<World>>);

impl SessionDeps for FakeDeps {
    fn now_ms(&self) -> i64 {
        lock(&self.0).clock
    }

    fn set_timer(&self, after: Duration, run: Run) -> Timer {
        let mut world = lock(&self.0);
        world.next_timer += 1;
        let key = (world.clock + after.as_millis() as i64, world.next_timer);
        world.timers.insert(key, run);
        let deps = self.clone();
        Timer::new(move || {
            let run = lock(&deps.0).timers.remove(&key);
            drop(run);
        })
    }

    fn fetch_ticket(&self, room_id: &RoomId, done: TicketCallback) {
        let next = {
            let mut world = lock(&self.0);
            world.ticket_calls.push(room_id.to_string());
            if world.hold_tickets {
                world.on_the_way.push(done);
                return;
            }
            world.tickets.pop_front()
        };
        done(next.unwrap_or_else(|| Ok(ticket("t-next", FIRST_URL))));
    }

    fn open_session(
        &self,
        url: String,
        ticket: String,
        cert_hashes: Vec<CertHash>,
        events: SessionEvents,
    ) -> Box<dyn RoomSession> {
        let session = Arc::new(FakeSession {
            url,
            ticket,
            cert_hashes,
            events,
            sent: Mutex::default(),
            datagrams: Mutex::default(),
            left: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });
        lock(&self.0).sessions.push(session.clone());
        Box::new(Link(session))
    }
}

struct Harness {
    deps: FakeDeps,
    store: SessionStore,
}

impl Harness {
    fn new() -> Self {
        let deps = FakeDeps::default();
        lock(&deps.0).clock = 1_000_000;
        let store = SessionStore::new(Arc::new(deps.clone()));
        Self { deps, store }
    }

    /// A store that has joined r1, which is in the room list.
    fn joined() -> (Self, Arc<RoomController>) {
        let h = Self::new();
        let c = h.join();
        h.store.sync_rooms(&[room("r1")]);
        h.last().joined();
        (h, c)
    }

    fn join(&self) -> Arc<RoomController> {
        self.store.join(room("r1"), first_ticket())
    }

    /// Runs every timer due within `ms`, in order.
    fn advance(&self, ms: i64) {
        let until = lock(&self.deps.0).clock + ms;
        loop {
            let run = {
                let mut world = lock(&self.deps.0);
                match world.timers.first_key_value() {
                    Some((&(at, _), _)) if at <= until => {
                        world.clock = at;
                        world.timers.pop_first().unwrap().1
                    }
                    _ => {
                        world.clock = until;
                        return;
                    }
                }
            };
            run();
        }
    }

    /// Takes the timer due next out of the clock's hands: one that is going off as it is cancelled.
    fn next_timer(&self) -> Run {
        lock(&self.deps.0).timers.pop_first().unwrap().1
    }

    fn sessions(&self) -> usize {
        lock(&self.deps.0).sessions.len()
    }

    fn last(&self) -> Arc<FakeSession> {
        lock(&self.deps.0).sessions.last().unwrap().clone()
    }

    fn ticket_calls(&self) -> Vec<String> {
        lock(&self.deps.0).ticket_calls.clone()
    }

    fn next_ticket(&self, ticket: Result<RoomTicket, RestError>) {
        lock(&self.deps.0).tickets.push_back(ticket);
    }
}

/// A view that writes down what it hears.
#[derive(Clone, Default)]
struct View {
    states: Arc<Mutex<Vec<u32>>>,
    volatile: Arc<Mutex<Vec<Vec<u8>>>>,
    replies: Arc<Mutex<Vec<ActionReply>>>,
    statuses: Arc<Mutex<Vec<RoomControllerState>>>,
}

impl RoomViewSink for View {
    fn on_state(&self, frame: StateFrame) {
        lock(&self.states).push(frame.generation);
    }

    fn on_volatile(&self, payload: &[u8]) {
        lock(&self.volatile).push(payload.to_vec());
    }

    fn on_reply(&self, reply: ActionReply) {
        lock(&self.replies).push(reply);
    }

    fn on_status(&self, state: RoomControllerState) {
        lock(&self.statuses).push(state);
    }
}

impl View {
    fn attached(room: &RoomController) -> (Self, RoomAttachment) {
        let view = Self::default();
        let attachment = room.attach(Box::new(view.clone()));
        (view, attachment)
    }

    fn states(&self) -> Vec<u32> {
        lock(&self.states).clone()
    }

    fn replies(&self) -> Vec<ActionReply> {
        lock(&self.replies).clone()
    }
}

type Call = Box<dyn Fn(&StateFrame) + Send + Sync>;

/// A view that does something with each frame of state.
struct Acting(Call);

impl Acting {
    fn attached(
        room: &RoomController,
        act: impl Fn(&StateFrame) + Send + Sync + 'static,
    ) -> RoomAttachment {
        room.attach(Box::new(Self(Box::new(act))))
    }
}

impl RoomViewSink for Acting {
    fn on_state(&self, frame: StateFrame) {
        (self.0)(&frame);
    }
}

/// A view that is held up in its first frame of state: `entered` tells when, and `go_on` lets it
/// go on. `heard` counts the frames it is done with.
struct HeldUp {
    entered: mpsc::Receiver<()>,
    go_on: mpsc::Sender<()>,
    heard: Arc<AtomicU32>,
}

impl HeldUp {
    fn attached(room: &RoomController) -> (Self, RoomAttachment) {
        let (enter, entered) = mpsc::channel();
        let (go_on, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let heard = Arc::new(AtomicU32::new(0));
        let count = heard.clone();
        let attachment = Acting::attached(room, move |_| {
            if count.load(Ordering::SeqCst) == 0 {
                enter.send(()).unwrap();
                lock(&wait).recv_timeout(PATIENCE).unwrap();
            }
            count.fetch_add(1, Ordering::SeqCst);
        });
        let held_up = Self {
            entered,
            go_on,
            heard,
        };
        (held_up, attachment)
    }

    fn heard(&self) -> u32 {
        self.heard.load(Ordering::SeqCst)
    }
}

/// Runs `run` on a thread of its own. What comes back says when it is done; it is not waited for
/// otherwise, so that one that hangs fails the test rather than hanging it.
fn on_a_thread(run: impl FnOnce() + Send + 'static) -> mpsc::Receiver<()> {
    let (done, is_done) = mpsc::channel();
    thread::spawn(move || {
        run();
        let _ = done.send(());
    });
    is_done
}

fn room_id(id: &str) -> RoomId {
    RoomId::new(id).unwrap()
}

fn room(id: &str) -> ActivityRoom {
    room_with(id, json!([]))
}

fn room_with(id: &str, clients: Value) -> ActivityRoom {
    let ready = json!([{
        "id": id, "channel_id": "1", "activity_id": "tic_tac_toe", "creator": "1",
        "clients": clients, "opened_at": 1
    }]);
    rooms_from_ready(&ready).remove(0)
}

fn ticket(ticket: &str, url: &str) -> RoomTicket {
    serde_json::from_value(json!({"ticket": ticket, "url": url, "ttl_ms": 30000})).unwrap()
}

fn first_ticket() -> RoomTicket {
    ticket("t0", FIRST_URL)
}

fn ticket_with_hashes(name: &str, cert_hashes: &[&str]) -> RoomTicket {
    RoomTicket {
        cert_hashes: cert_hashes.iter().map(|byte| byte.repeat(32)).collect(),
        ..ticket(name, FIRST_URL)
    }
}

fn refused(code: &str) -> Result<RoomTicket, RestError> {
    Err(RestError {
        code: Some(code.to_owned()),
        status: None,
        message: code.to_owned(),
    })
}

fn clients(ids: &[u64]) -> Vec<ClientId> {
    ids.iter().copied().map(ClientId::from).collect()
}

fn status(room: &RoomController) -> RoomStatus {
    room.state_snapshot().status
}

fn generations(room: &RoomController) -> Vec<u32> {
    room.state_log().iter().map(|f| f.generation).collect()
}

fn not_connected(id: u32) -> ActionReply {
    ActionReply::Rejected {
        id,
        reason: "not_connected".to_owned(),
    }
}

#[test]
fn the_session_url_is_the_ticket_url_with_the_version() {
    for (url, with_version) in [
        ("https://h:9876/rooms/abc", "https://h:9876/rooms/abc?v=1"),
        (
            "https://h:9876/rooms/abc?v=7&x=1",
            "https://h:9876/rooms/abc?v=1&x=1",
        ),
        ("https://h/r?x=1&vv=2", "https://h/r?x=1&vv=2&v=1"),
        ("https://h/r?v=2&v=3", "https://h/r?v=1"),
        ("https://[::1]:9876/r?#top", "https://[::1]:9876/r?v=1"),
    ] {
        assert_eq!(session_url(url).as_deref(), Some(with_version));
    }
    for bad in [
        "not a url",
        "",
        "https://",
        "https:///r",
        "http://h/r",
        "https://h /r",
    ] {
        assert_eq!(session_url(bad), None, "{bad:?}");
    }
}

#[test]
fn certificate_hashes_decode_64_hex_characters_and_skip_anything_else() {
    // What is not a list of strings leaves the ticket without hashes.
    for list in [json!(null), json!("ab".repeat(32)), json!({})] {
        let ticket: RoomTicket =
            serde_json::from_value(json!({"ticket": "t", "cert_hashes": list})).unwrap();
        assert!(certificate_hashes(&ticket.cert_hashes).is_empty());
    }
    let known: CertHash = std::array::from_fn(|i| if i % 2 == 0 { 0x00 } else { 0xff });
    assert_eq!(certificate_hashes(&["00ff".repeat(16)]), [known]);
    assert_eq!(certificate_hashes(&["00FF".repeat(16)]), [known]);
    let mixed: RoomTicket = serde_json::from_value(json!({"ticket": "t", "cert_hashes": [
        "ab".repeat(32), "a".repeat(63), "cd".repeat(31) + "cg", 7, "ef".repeat(32), "é".repeat(32)
    ]}))
    .unwrap();
    assert_eq!(
        certificate_hashes(&mixed.cert_hashes),
        [[0xab; 32], [0xef; 32]]
    );
    assert_eq!(
        certificate_hashes(&["01", "02", "03"].map(|byte| byte.repeat(32))),
        [[1; 32], [2; 32], [3; 32]]
    );
}

#[test]
fn a_session_opens_with_the_decoded_hashes_of_its_ticket() {
    let h = Harness::new();
    h.store
        .join(room("r1"), ticket_with_hashes("t0", &["ab", "cd"]));
    assert_eq!(h.last().cert_hashes, [[0xab; 32], [0xcd; 32]]);
}

#[test]
fn a_ticket_without_hashes_opens_a_session_with_none() {
    let h = Harness::new();
    h.join();
    assert!(h.last().cert_hashes.is_empty());
}

#[test]
fn a_reconnect_uses_the_hashes_of_the_new_ticket_not_the_first_one() {
    let h = Harness::new();
    h.store
        .join(room("r1"), ticket_with_hashes("t0", &["ab", "cd"]));
    h.store.sync_rooms(&[room("r1")]);
    h.last().joined();
    h.next_ticket(Ok(ticket_with_hashes("t1", &["cd", "ef"])));
    h.last().end();
    h.advance(1000);
    assert_eq!(h.sessions(), 2);
    assert_eq!(h.last().ticket, "t1");
    assert_eq!(h.last().cert_hashes, [[0xcd; 32], [0xef; 32]]);
}

#[test]
fn reconnect_delays_are_1_2_4_then_8_seconds_each_time() {
    assert_eq!(
        [0, 1, 2, 3, 4, 9].map(|attempt| reconnect_delay(attempt).as_secs()),
        [1, 2, 4, 8, 8, 8]
    );
}

#[test]
fn join_opens_one_session_with_the_given_ticket_and_joins_it() {
    let h = Harness::new();
    let c = h.join();
    assert_eq!(h.sessions(), 1);
    assert_eq!(h.last().url, "https://rooms.example:9876/rooms/r1?v=1");
    assert_eq!(h.last().ticket, "t0");
    assert_eq!(status(&c), RoomStatus::Connecting);
    assert!(!c.state_snapshot().joined_once);
    h.last().joined();
    let state = c.state_snapshot();
    assert_eq!(state.status, RoomStatus::Joined);
    assert_eq!(state.you, Some(ClientId::from(2)));
    assert_eq!(state.creator, Some(ClientId::from(1)));
    assert_eq!(state.clients, clients(&[1, 2]));
    assert_eq!(state.clock_offset_ms, 500);
    assert!(state.joined_once);
    // A second join of the same room keeps the one session.
    assert!(Arc::ptr_eq(&h.join(), &c));
    assert_eq!(h.sessions(), 1);
    assert_eq!(h.store.room_ids(), [room_id("r1")]);
}

#[test]
fn a_ticket_without_url_fails_and_does_not_retry() {
    let h = Harness::new();
    let no_url = RoomTicket {
        url: None,
        ..first_ticket()
    };
    let c = h.store.join(room("r1"), no_url);
    assert_eq!(status(&c), RoomStatus::Failed);
    assert_eq!(c.state_snapshot().failure, Some(RoomFailure::NoEndpoint));
    assert_eq!(h.sessions(), 0);
    h.advance(60_000);
    assert!(h.ticket_calls().is_empty());
}

#[test]
fn the_state_log_is_the_last_snapshot_and_the_deltas_after_it() {
    let h = Harness::new();
    let c = h.join();
    let s = h.last();
    s.state(StateKind::Snapshot, 1);
    s.joined();
    s.state(StateKind::Delta, 2);
    s.state(StateKind::Delta, 3);
    assert_eq!(generations(&c), [1, 2, 3]);
    s.state(StateKind::Snapshot, 4);
    s.state(StateKind::Delta, 5);
    assert_eq!(generations(&c), [4, 5]);
}

#[test]
fn a_view_attached_later_is_given_the_state_and_the_log_then_what_is_new() {
    let (h, c) = Harness::joined();
    h.last().state(StateKind::Snapshot, 4);
    h.last().state(StateKind::Delta, 5);
    let (view, _attached) = View::attached(&c);
    assert_eq!(view.states(), [4, 5]);
    assert_eq!(lock(&view.statuses).as_slice(), [c.state_snapshot()]);
    h.last().state(StateKind::Delta, 6);
    assert_eq!(view.states(), [4, 5, 6]);
}

#[test]
fn views_get_state_volatile_and_only_their_own_replies_under_their_own_ids() {
    let h = Harness::new();
    let c = h.join();
    h.last().joined();
    let (a, va) = View::attached(&c);
    let (b, vb) = View::attached(&c);
    let sit = json!({"type": "sit"});
    let place = json!({"type": "place", "cell": 4});
    assert_eq!(
        c.send_action(va.view_id(), 1, sit.clone()),
        ActionSendResult::Sent
    );
    assert_eq!(
        c.send_action(vb.view_id(), 1, place.clone()),
        ActionSendResult::Sent
    );
    assert_eq!(
        h.last().sent(),
        [
            json!({"t": "action", "id": 1, "data": sit}),
            json!({"t": "action", "id": 2, "data": place})
        ]
    );
    let s = h.last();
    s.control(json!({"t": "rejected", "id": 2, "reason": "not_your_turn"}));
    s.control(json!({"t": "ok", "id": 1, "generation": 7}));
    s.control(json!({"t": "ok", "id": 1, "generation": 7}));
    assert_eq!(
        a.replies(),
        [ActionReply::Ok {
            id: 1,
            generation: 7
        }]
    );
    assert_eq!(
        b.replies(),
        [ActionReply::Rejected {
            id: 1,
            reason: "not_your_turn".to_owned()
        }]
    );
    s.state(StateKind::Snapshot, 7);
    s.event(SessionEvent::Volatile(vec![9]));
    assert_eq!(a.states(), [7]);
    assert_eq!(*lock(&b.volatile), [[9]]);
    // A detached view gets nothing more.
    vb.detach();
    s.state(StateKind::Delta, 8);
    assert_eq!(b.states(), [7]);
    assert_eq!(a.states(), [7, 8]);
}

#[test]
fn actions_while_not_joined_or_oversized_are_refused_locally() {
    let h = Harness::new();
    let c = h.join();
    let (_, v) = View::attached(&c);
    assert_eq!(
        c.send_action(v.view_id(), 1, json!({"type": "sit"})),
        ActionSendResult::NotConnected
    );
    assert!(!c.send_input(vec![1]));
    h.last().joined();
    assert_eq!(
        c.send_action(v.view_id(), 2, json!("x".repeat(5000))),
        ActionSendResult::TooLarge
    );
    assert!(h.last().sent().is_empty());
    assert!(c.send_input(vec![1]));
    assert_eq!(*lock(&h.last().datagrams), [[1]]);
}

#[test]
fn a_drop_rejects_in_flight_actions_and_reconnects_with_a_new_ticket_after_1_s() {
    let (h, c) = Harness::joined();
    let (view, v) = View::attached(&c);
    c.send_action(v.view_id(), 5, json!({"type": "sit"}));
    h.last().event(SessionEvent::End(Some("gone".to_owned())));
    assert_eq!(status(&c), RoomStatus::Reconnecting);
    assert_eq!(view.replies(), [not_connected(5)]);
    h.advance(999);
    assert!(h.ticket_calls().is_empty());
    h.advance(1);
    assert_eq!(h.ticket_calls(), ["r1"]);
    assert_eq!(h.sessions(), 2);
    assert_eq!(h.last().ticket, "t-next");
    h.last().joined();
    assert_eq!(status(&c), RoomStatus::Joined);
}

#[test]
fn reconnects_back_off_1_2_4_8_8_s_and_reset_after_a_join() {
    let (h, c) = Harness::joined();
    let mut gaps = Vec::new();
    for _ in 0..5 {
        h.last().end();
        let before = h.ticket_calls().len();
        let mut waited = 0;
        while h.ticket_calls().len() == before {
            h.advance(500);
            waited += 500;
        }
        gaps.push(waited);
    }
    assert_eq!(gaps, [1000, 2000, 4000, 8000, 8000]);
    h.last().joined();
    h.last().end();
    h.advance(1000);
    assert_eq!(h.ticket_calls().len(), 6);
    assert_eq!(status(&c), RoomStatus::Reconnecting);
}

#[test]
fn an_attempt_that_does_not_reach_joined_in_10_s_counts_as_a_drop() {
    let h = Harness::new();
    let c = h.join();
    h.store.sync_rooms(&[room("r1")]);
    let first = h.last();
    h.advance(JOIN_TIMEOUT.as_millis() as i64 - 1);
    assert_eq!(status(&c), RoomStatus::Connecting);
    h.advance(1);
    assert!(first.closed());
    assert_eq!(status(&c), RoomStatus::Reconnecting);
    h.advance(1000);
    assert_eq!(h.sessions(), 2);
}

#[test]
fn a_ticket_error_retries_and_room_not_found_ends_the_room() {
    let (h, c) = Harness::joined();
    h.next_ticket(refused("unavailable"));
    h.next_ticket(refused("room_not_found"));
    h.last().end();
    h.advance(1000);
    assert_eq!(status(&c), RoomStatus::Reconnecting);
    h.advance(2000);
    assert_eq!(status(&c), RoomStatus::Closed);
    assert_eq!(c.state_snapshot().close_reason, None);
    h.advance(60_000);
    assert_eq!(h.ticket_calls().len(), 2);
}

#[test]
fn the_closed_frame_ends_the_room_with_its_reason_and_stops_reconnecting() {
    let (h, c) = Harness::joined();
    let (view, v) = View::attached(&c);
    c.send_action(v.view_id(), 1, json!({"type": "sit"}));
    let s = h.last();
    s.control(json!({"t": "closed", "reason": "forced"}));
    assert_eq!(status(&c), RoomStatus::Closed);
    assert_eq!(c.state_snapshot().close_reason.as_deref(), Some("forced"));
    assert_eq!(view.replies(), [not_connected(1)]);
    // A release before the server has closed the session closes it, with nothing to leave.
    h.store.release(&room_id("r1"));
    assert!(!s.left());
    assert!(s.closed());
    s.end();
    h.advance(60_000);
    assert!(h.ticket_calls().is_empty());
    assert_eq!(status(&c), RoomStatus::Closed);
}

#[test]
fn a_room_gone_from_the_list_ends_it_and_a_closed_frame_after_that_still_gives_the_reason() {
    let (h, c) = Harness::joined();
    h.store.sync_rooms(&[]);
    assert_eq!(status(&c), RoomStatus::Closed);
    assert_eq!(c.state_snapshot().close_reason, None);
    // The session is left open for the closed frame.
    assert!(!h.last().closed());
    h.last()
        .control(json!({"t": "closed", "reason": "channel_deleted"}));
    assert_eq!(
        c.state_snapshot().close_reason.as_deref(),
        Some("channel_deleted")
    );
}

#[test]
fn a_room_gone_from_the_list_while_reconnecting_ends_it_without_another_attempt() {
    let (h, c) = Harness::joined();
    h.last().end();
    h.store.sync_rooms(&[]);
    assert_eq!(status(&c), RoomStatus::Closed);
    h.advance(60_000);
    assert!(h.ticket_calls().is_empty());
}

#[test]
fn a_room_not_yet_in_the_list_is_not_taken_as_gone() {
    let h = Harness::new();
    let c = h.join();
    h.store.sync_rooms(&[room("other")]);
    assert_eq!(status(&c), RoomStatus::Connecting);
    h.last().joined();
    h.store
        .sync_rooms(&[room("other"), room_with("r1", json!(["1", "2"]))]);
    assert_eq!(c.state_snapshot().room.clients, clients(&[1, 2]));
    h.store.sync_rooms(&[room("other")]);
    assert_eq!(status(&c), RoomStatus::Closed);
}

#[test]
fn the_room_list_known_before_a_join_counts_at_once() {
    let h = Harness::new();
    h.store.sync_rooms(&[room_with("r1", json!(["1"]))]);
    let c = h.join();
    assert_eq!(c.state_snapshot().room.clients, clients(&[1]));
    h.store.sync_rooms(&[]);
    assert_eq!(status(&c), RoomStatus::Closed);
}

#[test]
fn clients_frames_update_the_clients_and_busy_is_kept_on_the_controller() {
    let h = Harness::new();
    let c = h.join();
    h.last().joined();
    let (view, _attached) = View::attached(&c);
    lock(&view.statuses).clear();
    h.last()
        .control(json!({"t": "clients", "clients": ["1", "2", "3"]}));
    assert_eq!(c.state_snapshot().clients, clients(&[1, 2, 3]));
    c.set_busy(true);
    c.set_busy(true);
    assert!(c.state_snapshot().busy);
    let seen: Vec<_> = lock(&view.statuses)
        .iter()
        .map(|state| (state.clients.len(), state.busy))
        .collect();
    assert_eq!(seen, [(3, false), (3, true)]);
    h.last().control(json!({"t": "mystery"}));
    assert_eq!(status(&c), RoomStatus::Joined);
}

#[test]
fn release_leaves_a_joined_session_closes_any_other_and_stops_everything() {
    let (h, c) = Harness::joined();
    let changes = Arc::new(AtomicU32::new(0));
    let count = changes.clone();
    let _subscription = h.store.subscribe(move || {
        count.fetch_add(1, Ordering::Relaxed);
    });
    let version = h.store.version();
    h.store.release(&room_id("r1"));
    assert!(h.last().left());
    assert!(h.store.get(&room_id("r1")).is_none());
    assert!(changes.load(Ordering::Relaxed) >= 1);
    assert!(h.store.version() > version);
    // A session still connecting is closed rather than left.
    let d = h.store.join(
        room("r2"),
        ticket("t0", "https://rooms.example:9876/rooms/r2"),
    );
    h.store.release(&room_id("r2"));
    assert!(h.last().closed());
    assert!(!h.last().left());
    // A late end or ticket after release does nothing.
    h.last().end();
    h.advance(60_000);
    assert!(h.ticket_calls().is_empty());
    assert_eq!(status(&d), RoomStatus::Connecting);
    assert_eq!(status(&c), RoomStatus::Joined);
}

#[test]
fn release_after_the_room_is_taken_as_gone_still_leaves_a_session_in_the_room() {
    let (h, c) = Harness::joined();
    h.store.sync_rooms(&[]);
    assert_eq!(status(&c), RoomStatus::Closed);
    h.store.release(&room_id("r1"));
    assert!(h.last().left());
    // One that never reached the room is closed instead.
    h.store.sync_rooms(&[room("r2")]);
    h.store.join(
        room("r2"),
        ticket("t0", "https://rooms.example:9876/rooms/r2"),
    );
    h.store.sync_rooms(&[]);
    h.store.release(&room_id("r2"));
    assert!(!h.last().left());
    assert!(h.last().closed());
}

#[test]
fn stale_callbacks_from_an_earlier_session_are_ignored() {
    let (h, c) = Harness::joined();
    let old = h.last();
    old.end();
    h.advance(1000);
    let fresh = h.last();
    assert!(!Arc::ptr_eq(&fresh, &old));
    old.control(json!({"t": "closed", "reason": "empty"}));
    old.state(StateKind::Snapshot, 99);
    assert_eq!(status(&c), RoomStatus::Reconnecting);
    assert!(c.state_log().is_empty());
    fresh.joined();
    assert_eq!(status(&c), RoomStatus::Joined);
}

#[test]
fn a_view_may_use_the_room_from_a_call_and_still_hears_things_in_order() {
    /// Sits down as soon as the room is joined, and marks the room busy on the first state.
    struct Eager {
        room: Arc<RoomController>,
        heard: Arc<Mutex<Vec<String>>>,
    }
    impl RoomViewSink for Eager {
        fn on_state(&self, frame: StateFrame) {
            self.room.set_busy(true);
            lock(&self.heard).push(format!("state {}", frame.generation));
        }

        fn on_status(&self, state: RoomControllerState) {
            let busy = state.busy;
            lock(&self.heard).push(format!("{:?} busy={busy}", state.status));
        }
    }
    let h = Harness::new();
    let c = h.join();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let _attached = c.attach(Box::new(Eager {
        room: c.clone(),
        heard: heard.clone(),
    }));
    h.last().joined();
    h.last().state(StateKind::Snapshot, 1);
    assert_eq!(
        *lock(&heard),
        [
            "Connecting busy=false",
            "Joined busy=false",
            "state 1",
            "Joined busy=true"
        ]
    );
}

#[test]
fn a_released_room_tells_its_views_nothing_more() {
    let (h, c) = Harness::joined();
    let (view, _attached) = View::attached(&c);
    let heard = lock(&view.statuses).len();
    h.store.release(&room_id("r1"));
    c.set_busy(true);
    h.last().state(StateKind::Snapshot, 1);
    assert_eq!(lock(&view.statuses).len(), heard);
    assert!(view.states().is_empty());
    let (late, _attached) = View::attached(&c);
    assert!(lock(&late.statuses).is_empty());
}

#[test]
fn views_on_other_threads_miss_and_repeat_nothing_while_frames_come() {
    const THREADS: u32 = 4;
    const ATTACHES: u32 = 50;
    const FRAMES_PER_ATTACH: u32 = 10;
    let (h, c) = Harness::joined();
    h.last().state(StateKind::Snapshot, 0);
    let begun = AtomicU32::new(0);
    thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                for _ in 0..ATTACHES {
                    begun.fetch_add(1, Ordering::Relaxed);
                    let (view, attached) = View::attached(&c);
                    // Another thread may still be at telling it, but it is to hear all of this.
                    let due = c.state_log().len();
                    let started = Instant::now();
                    while view.states().len() < due {
                        assert!(started.elapsed() < PATIENCE, "frames were missed");
                        thread::yield_now();
                    }
                    attached.detach();
                    let states = view.states();
                    let expected: Vec<_> = (0..).take(states.len()).collect();
                    assert_eq!(states, expected);
                }
            });
        }
        // Some frames for each attach, so that they come throughout.
        let session = h.last();
        let begun = &begun;
        scope.spawn(move || {
            for generation in 1..=THREADS * ATTACHES * FRAMES_PER_ATTACH {
                let started = Instant::now();
                while begun.load(Ordering::Relaxed) * FRAMES_PER_ATTACH < generation {
                    if started.elapsed() > PATIENCE {
                        // The attaches have stopped, which fails the test on their side.
                        return;
                    }
                    thread::yield_now();
                }
                session.state(StateKind::Delta, generation);
            }
        });
    });
}

#[test]
fn a_view_that_panics_is_let_go_and_everyone_else_hears_on() {
    let (h, c) = Harness::joined();
    let calls = Arc::new(AtomicU32::new(0));
    let count = calls.clone();
    let panics = Acting::attached(&c, move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        panic!("a view that breaks");
    });
    let (other, _attached) = View::attached(&c);
    let changes = Arc::new(AtomicU32::new(0));
    let count = changes.clone();
    let _subscription = h.store.subscribe(move || {
        count.fetch_add(1, Ordering::Relaxed);
    });
    let version = h.store.version();
    let s = h.last();
    for generation in 1..=4 {
        s.state(StateKind::Delta, generation);
    }
    s.control(json!({"t": "closed", "reason": "forced"}));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(other.states(), [1, 2, 3, 4]);
    let last = lock(&other.statuses).last().unwrap().status;
    assert_eq!(last, RoomStatus::Closed);
    assert_eq!(changes.load(Ordering::Relaxed), 1);
    assert_eq!(h.store.version(), version + 1);
    panics.detach();
}

#[test]
fn a_view_that_panics_in_its_call_and_again_as_it_goes_costs_the_others_no_frame() {
    struct Broken;
    impl RoomViewSink for Broken {
        fn on_state(&self, _: StateFrame) {
            panic!("a view that breaks");
        }
    }
    impl Drop for Broken {
        fn drop(&mut self) {
            panic!("and breaks again");
        }
    }
    let (h, c) = Harness::joined();
    let _broken = c.attach(Box::new(Broken));
    let (other, _attached) = View::attached(&c);
    h.last().state(StateKind::Snapshot, 1);
    h.last().state(StateKind::Delta, 2);
    assert_eq!(other.states(), [1, 2]);
}

#[test]
fn a_panic_while_views_are_told_leaves_the_telling_to_the_next() {
    let (h, c) = Harness::joined();
    let (view, _attached) = View::attached(&c);
    lock(&c.0.inner).delivering = true;
    let broke_off = catch_unwind(AssertUnwindSafe(|| {
        let _delivering = Delivering(&c.0);
        panic!("something that breaks");
    }));
    assert!(broke_off.is_err());
    h.last().state(StateKind::Snapshot, 1);
    assert_eq!(view.states(), [1]);
}

#[test]
fn a_listener_that_panics_keeps_nothing_from_the_others_or_the_room() {
    let (h, c) = Harness::joined();
    // On both sides of it, whatever the order they are called in.
    let heard: [_; 8] = std::array::from_fn(|_| Arc::new(AtomicU32::new(0)));
    let mut subscriptions = Vec::new();
    for (at, heard) in heard.iter().enumerate() {
        let heard = heard.clone();
        subscriptions.push(h.store.subscribe(move || {
            heard.fetch_add(1, Ordering::Relaxed);
        }));
        if at == 3 {
            subscriptions.push(h.store.subscribe(|| panic!("a listener that breaks")));
        }
    }
    c.set_busy(true);
    c.set_busy(false);
    assert!(heard.iter().all(|heard| heard.load(Ordering::Relaxed) == 2));
}

#[test]
fn a_view_detached_from_another_views_call_is_not_given_the_frame_being_told() {
    let (h, c) = Harness::joined();
    let attachment = Arc::new(Mutex::new(None));
    let to_detach = attachment.clone();
    let _first = Acting::attached(&c, move |_| drop(lock(&to_detach).take()));
    let (second, attached) = View::attached(&c);
    *lock(&attachment) = Some(attached);
    h.last().state(StateKind::Snapshot, 1);
    assert!(second.states().is_empty());
}

#[test]
fn a_view_detached_or_released_during_another_views_call_is_not_called_after_that() {
    for release in [false, true] {
        let (h, c) = Harness::joined();
        let (first, _first) = HeldUp::attached(&c);
        let (second, attached) = View::attached(&c);
        let session = h.last();
        let told = on_a_thread(move || session.state(StateKind::Snapshot, 1));
        first.entered.recv_timeout(PATIENCE).unwrap();
        if release {
            // Its other view is in a call, which it waits for.
            let released = on_a_thread(move || h.store.release(&room_id("r1")));
            assert!(released.recv_timeout(A_WHILE).is_err());
            first.go_on.send(()).unwrap();
            released.recv_timeout(PATIENCE).unwrap();
            assert_eq!(first.heard(), 1);
        } else {
            attached.detach();
            first.go_on.send(()).unwrap();
        }
        told.recv_timeout(PATIENCE).unwrap();
        assert!(second.states().is_empty());
    }
}

#[test]
fn a_detach_waits_for_the_views_own_call_on_another_thread() {
    let (h, c) = Harness::joined();
    let (view, attached) = HeldUp::attached(&c);
    let session = h.last();
    let told = on_a_thread(move || {
        session.state(StateKind::Snapshot, 1);
        session.state(StateKind::Delta, 2);
    });
    view.entered.recv_timeout(PATIENCE).unwrap();
    let detached = on_a_thread(move || attached.detach());
    assert!(detached.recv_timeout(A_WHILE).is_err());
    view.go_on.send(()).unwrap();
    detached.recv_timeout(PATIENCE).unwrap();
    assert_eq!(view.heard(), 1);
    told.recv_timeout(PATIENCE).unwrap();
    assert_eq!(view.heard(), 1);
}

#[test]
fn a_view_may_detach_itself_or_release_its_room_from_its_own_call() {
    for release in [false, true] {
        let (h, c) = Harness::joined();
        let h = Arc::new(h);
        let attachment = Arc::new(Mutex::new(None));
        let calls = Arc::new(AtomicU32::new(0));
        let (own, count, harness) = (attachment.clone(), calls.clone(), h.clone());
        let attached = Acting::attached(&c, move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            if release {
                harness.store.release(&room_id("r1"));
            } else {
                drop(lock(&own).take());
            }
        });
        *lock(&attachment) = Some(attached);
        let session = h.last();
        let told = on_a_thread(move || {
            session.state(StateKind::Snapshot, 1);
            session.state(StateKind::Delta, 2);
        });
        told.recv_timeout(PATIENCE).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn views_of_two_rooms_may_detach_each_other_from_their_calls_at_once() {
    let h = Harness::new();
    let rooms = ["r1", "r2"].map(|id| {
        let room = h.store.join(room(id), first_ticket());
        h.last().joined();
        (room, h.last())
    });
    let attachments: [Arc<Mutex<Option<RoomAttachment>>>; 2] = Default::default();
    let both_in_a_call = Arc::new(std::sync::Barrier::new(2));
    for (at, (room, _)) in rooms.iter().enumerate() {
        let other = attachments[1 - at].clone();
        let both = both_in_a_call.clone();
        let attached = Acting::attached(room, move |_| {
            both.wait();
            let attachment = lock(&other).take();
            drop(attachment);
        });
        *lock(&attachments[at]) = Some(attached);
    }
    let told = rooms.map(|(_, session)| on_a_thread(move || session.state(StateKind::Snapshot, 1)));
    for told in told {
        told.recv_timeout(PATIENCE).unwrap();
    }
}

#[test]
fn a_view_refused_by_a_released_room_may_use_the_room_as_it_goes() {
    struct Leaving(Arc<RoomController>);
    impl RoomViewSink for Leaving {}
    impl Drop for Leaving {
        fn drop(&mut self) {
            self.0.set_busy(false);
            self.0.state_snapshot();
        }
    }
    let (h, c) = Harness::joined();
    h.store.release(&room_id("r1"));
    let attached = on_a_thread(move || drop(c.attach(Box::new(Leaving(c.clone())))));
    attached.recv_timeout(PATIENCE).unwrap();
}

#[test]
fn a_room_list_that_comes_while_an_older_one_is_told_of_is_the_one_that_stands() {
    let h = Harness::new();
    let ids = ["r1", "r2"];
    let [first, second] = ids.map(|id| h.store.join(room(id), first_ticket()));
    let list = |clients: Value| ids.map(|id| room_with(id, clients.clone()));
    h.store.sync_rooms(&list(json!([])));

    /// Has a newer list come, on another thread, the first time it hears of a list.
    struct Interrupts(Mutex<Option<Run>>);
    impl RoomViewSink for Interrupts {
        fn on_status(&self, state: RoomControllerState) {
            if state.room.clients.is_empty() {
                return;
            }
            let newer = lock(&self.0).take();
            if let Some(newer) = newer {
                on_a_thread(newer).recv_timeout(PATIENCE).unwrap();
            }
        }
    }
    let store = SessionStore(h.store.0.clone());
    let newer = list(json!(["1", "2"]));
    let interrupts = Interrupts(Mutex::new(Some(Box::new(move || store.sync_rooms(&newer)))));
    let _attached = first.attach(Box::new(interrupts));
    h.store.sync_rooms(&list(json!(["1"])));
    for room in [first, second] {
        assert_eq!(room.state_snapshot().room.clients, clients(&[1, 2]));
    }
}

#[test]
fn a_ticket_that_comes_after_the_room_was_left_or_is_over_opens_no_session() {
    for release in [false, true] {
        let (h, c) = Harness::joined();
        lock(&h.deps.0).hold_tickets = true;
        h.last().end();
        h.advance(1000);
        assert_eq!(h.ticket_calls(), ["r1"]);
        if release {
            h.store.release(&room_id("r1"));
        } else {
            h.store.sync_rooms(&[]);
        }
        let before = status(&c);
        let done = lock(&h.deps.0).on_the_way.pop().unwrap();
        done(Ok(ticket("t1", FIRST_URL)));
        assert_eq!(h.sessions(), 1);
        assert_eq!(status(&c), before);
    }
}

#[test]
fn a_room_left_or_over_before_it_starts_opens_no_session() {
    for left in [false, true] {
        let deps = FakeDeps::default();
        let c = RoomController::new(room("r1"), true, Arc::new(deps.clone()), Box::new(|| {}));
        if left {
            c.dispose();
        } else {
            c.0.with(Inner::gone);
        }
        c.start(first_ticket());
        assert!(lock(&deps.0).sessions.is_empty());
    }
}

#[test]
fn a_join_timer_that_goes_off_as_it_is_cancelled_does_not_drop_the_next_session() {
    let h = Harness::new();
    let c = h.join();
    let late = h.next_timer();
    h.last().end();
    h.advance(1000);
    assert_eq!(h.sessions(), 2);
    late();
    assert!(!h.last().closed());
    h.last().joined();
    assert_eq!(status(&c), RoomStatus::Joined);
}

#[test]
fn a_retry_asks_for_a_ticket_only_under_the_number_of_the_timer_that_is_set() {
    let (h, c) = Harness::joined();
    h.last().end();
    let set = lock(&c.0.inner).retry_timer.as_ref().unwrap().0;
    c.0.retry(set - 1);
    assert!(h.ticket_calls().is_empty());
    h.advance(1000);
    assert_eq!(h.ticket_calls(), ["r1"]);
}

#[test]
fn action_ids_start_over_from_1_and_never_are_0() {
    let (h, c) = Harness::joined();
    let (view, attached) = View::attached(&c);
    lock(&c.0.inner).next_wire_id = u32::MAX;
    for ui_id in [7, 8] {
        let sent = c.send_action(attached.view_id(), ui_id, json!({}));
        assert_eq!(sent, ActionSendResult::Sent);
    }
    let ids: Vec<_> = h.last().sent().iter().map(|m| m["id"].clone()).collect();
    assert_eq!(ids, [json!(u32::MAX), json!(1)]);
    h.last()
        .control(json!({"t": "ok", "id": 1, "generation": 3}));
    assert_eq!(
        view.replies(),
        [ActionReply::Ok {
            id: 8,
            generation: 3
        }]
    );
}
