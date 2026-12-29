//! The rooms' side of the program with a stand-in for the server's requests and for the sessions:
//! what is asked for with which session, and what the model makes of the answers.

use std::{
    collections::VecDeque,
    sync::{Mutex, mpsc},
};

use gpui::{AppContext as _, Entity, TestAppContext};
use pylon_activities_api::RestFuture;
use pylon_activities_core::transport::SessionEvent;
use pylon_call_api::{AccountState, ChannelInfo, ChannelKind, ClientEvent, Directory, EventLink};
use pylon_chat_api::{
    ActivityProtocolSupport, ActivityRoomClosed, ChannelId, ChatCommand, ChatEvent, ServerLimits,
};
use pylon_client_state::{
    Action, ActivityAction, ClientModel, TabAction, activities::HostWindow, chat::layout::Content,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::*;
use crate::app::{RESTART_WAIT_LIMIT, Wake};

const GENERAL: u64 = 100;
const GAME: &str = "tic_tac_toe";
/// Far more than anything here takes.
const PATIENCE: Duration = Duration::from_secs(10);

type Reply<T> = oneshot::Sender<Result<T, RestError>>;

/// The requests that were made, each until the test answers it.
#[derive(Default)]
struct Asked {
    /// Every request in words, with its session's number first.
    log: Vec<String>,
    lists: VecDeque<Reply<Vec<ActivityCatalogItem>>>,
    opens: VecDeque<Reply<OpenRoomResponse>>,
    tickets: VecDeque<Reply<RoomTicket>>,
    ends: VecDeque<Reply<()>>,
}

#[derive(Clone, Default)]
struct Server(Arc<Mutex<Asked>>);

impl Server {
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().log)
    }

    /// Answers the oldest request of its kind.
    fn answer<T>(
        &self,
        of: impl Fn(&mut Asked) -> &mut VecDeque<Reply<T>>,
        with: Result<T, RestError>,
    ) {
        let reply = of(&mut self.0.lock().unwrap()).pop_front();
        assert!(reply.expect("it was asked for").send(with).is_ok());
    }
}

impl ChatCore for Server {
    fn send(&self, _: Epoch, _: ChatCommand) {}

    fn activities(&self, epoch: Epoch) -> Arc<dyn ActivityRest> {
        Arc::new(Requests(epoch, self.clone()))
    }
}

struct Requests(Epoch, Server);

impl Requests {
    fn ask<T: Send + 'static>(
        &self,
        what: String,
        of: impl Fn(&mut Asked) -> &mut VecDeque<Reply<T>>,
    ) -> RestFuture<T> {
        let (reply, answer) = oneshot::channel();
        let mut asked = self.1.0.lock().unwrap();
        asked.log.push(format!("{} {what}", self.0));
        of(&mut asked).push_back(reply);
        Box::pin(async move { answer.await.unwrap_or_else(|_| Err(refused("gone"))) })
    }
}

impl ActivityRest for Requests {
    fn list_activities(&self) -> RestFuture<Vec<ActivityCatalogItem>> {
        self.ask("list".into(), |asked| &mut asked.lists)
    }

    fn open_room(&self, channel: &ChannelId, activity: &str) -> RestFuture<OpenRoomResponse> {
        self.ask(format!("open {activity} in {channel}"), |asked| {
            &mut asked.opens
        })
    }

    fn room_ticket(&self, room: &RoomId) -> RestFuture<RoomTicket> {
        self.ask(format!("ticket for {room}"), |asked| &mut asked.tickets)
    }

    fn end_room(&self, room: &RoomId) -> RestFuture<()> {
        self.ask(format!("end {room}"), |asked| &mut asked.ends)
    }
}

/// One session that was opened.
#[derive(Clone)]
struct Line {
    ticket: String,
    /// `None` once it has ended.
    events: Arc<Mutex<Option<SessionEvents>>>,
    did: Arc<Mutex<Vec<&'static str>>>,
}

impl Line {
    fn says(&self, control: Value) {
        let Value::Object(control) = control else {
            panic!("a control frame is an object");
        };
        let events = self.events.lock().unwrap();
        events.as_ref().expect("a session")(SessionEvent::Control(control));
    }

    fn joined(&self) {
        self.says(json!({
            "t": "joined", "you": "1", "creator": "1", "clients": ["1"], "now_ms": 0,
        }));
    }

    fn ends(&self) {
        let events = self.events.lock().unwrap().take();
        events.expect("a session")(SessionEvent::End(None));
    }

    fn did(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.did.lock().unwrap())
    }
}

struct LineSession(Line);

impl RoomSession for LineSession {
    fn send(&self, _: Vec<u8>) {
        self.0.did.lock().unwrap().push("send");
    }

    fn send_datagram(&self, _: &[u8]) {}

    fn leave(&self) {
        self.0.did.lock().unwrap().push("leave");
    }

    fn close(&self) {
        self.0.did.lock().unwrap().push("close");
    }
}

struct Rig {
    app: Entity<ClientApp>,
    server: Server,
    lines: Arc<Mutex<Vec<Line>>>,
    heard: mpsc::Receiver<(Epoch, Heard)>,
}

fn id(n: u64) -> ChannelId {
    n.into()
}

fn room_id(name: &str) -> RoomId {
    RoomId::new(name).unwrap()
}

fn a_room(name: &str) -> ActivityRoom {
    ActivityRoom {
        id: room_id(name),
        channel_id: id(GENERAL),
        activity_id: GAME.into(),
        creator: id(1),
        clients: Vec::new(),
        opened_at: 1,
        detail: None,
    }
}

fn a_ticket(ticket: &str) -> RoomTicket {
    RoomTicket {
        ticket: ticket.into(),
        url: Some("https://rooms.example/room".into()),
        cert_hashes: Vec::new(),
        ttl_ms: 30_000,
    }
}

fn refused(code: &str) -> RestError {
    RestError {
        code: Some(code.into()),
        status: Some(400),
        message: format!("refused: {code}"),
    }
}

impl Rig {
    /// Signed in, on a server whose rooms we can use, in a session with the number 1.
    fn new(cx: &mut TestAppContext) -> Self {
        let server = Server::default();
        let lines = Arc::<Mutex<Vec<Line>>>::default();
        let (tell, heard) = mpsc::channel();
        let opened = Arc::clone(&lines);
        let app = cx.new(|cx| {
            let model = ClientModel::new_at(Instant::now(), 1_700_000_000_000);
            let mut app = ClientApp::new_for_test(model, cx);
            app.chat = Some(Arc::new(server.clone()));
            app.activities = ActivityRuntime::opening(
                Arc::new(move |epoch, heard| {
                    let _ = tell.send((epoch, heard));
                }),
                Arc::new(move |_, _, ticket, _, events| {
                    let line = Line {
                        ticket,
                        events: Arc::new(Mutex::new(Some(events))),
                        did: Arc::default(),
                    };
                    opened.lock().unwrap().push(line.clone());
                    Box::new(LineSession(line))
                }),
            );
            app
        });
        let rig = Self {
            app,
            server,
            lines,
            heard,
        };
        let directory = Directory {
            server_name: "Pylon HQ".into(),
            channels: vec![ChannelInfo {
                id: id(GENERAL),
                name: "General".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
                icon: None,
            }],
            ..Directory::default()
        };
        let online = AccountState::Online {
            me: id(1),
            server: "pylon.example".into(),
            link: EventLink::Connected,
        };
        rig.wake(Wake::Core(ClientEvent::Account(online)), cx);
        rig.wake(Wake::Core(ClientEvent::Directory(Arc::new(directory))), cx);
        rig.session(1, cx);
        rig
    }

    /// The server's side of signing in.
    fn session(&self, epoch: Epoch, cx: &mut TestAppContext) {
        let support = ActivityProtocolSupport {
            activities: Some(vec![1]),
        };
        for event in [
            ChatEvent::SessionOpened { me: id(1) },
            ChatEvent::ServerLimits(ServerLimits::default()),
            ChatEvent::ActivitySupport(support),
        ] {
            self.chat(epoch, event, cx);
        }
    }

    fn wake(&self, wake: Wake, cx: &mut TestAppContext) {
        self.app
            .update(cx, |app, cx| app.process_wake_batch(vec![wake], cx));
        cx.run_until_parked();
    }

    fn chat(&self, epoch: Epoch, event: ChatEvent, cx: &mut TestAppContext) {
        self.wake(Wake::Chat(epoch, Box::new(event)), cx);
    }

    fn act(&self, action: Action, cx: &mut TestAppContext) {
        self.app.update(cx, |app, cx| app.act(action, cx));
        cx.run_until_parked();
    }

    fn read<T>(&self, cx: &TestAppContext, read: impl FnOnce(&ClientModel) -> T) -> T {
        self.app.read_with(cx, |app, _| read(app.model()))
    }

    /// The next thing the program hears that is not only that a session changed.
    fn answer(&self) -> (Epoch, Heard) {
        loop {
            let heard = self.heard.recv_timeout(PATIENCE).expect("an answer");
            if !matches!(heard.1, Heard::SessionsChanged) {
                return heard;
            }
        }
    }

    /// Hands the program what it hears until the model is as wanted.
    #[track_caller]
    fn until(&self, cx: &mut TestAppContext, wanted: impl Fn(&ClientModel) -> bool) {
        while !self.read(cx, &wanted) {
            let heard = self.heard.recv_timeout(PATIENCE);
            let (epoch, heard) = heard.expect("the model never came to be as wanted");
            self.wake(Wake::Activities(epoch, heard), cx);
        }
    }

    /// Hands the program one answer.
    fn hear_answer(&self, cx: &mut TestAppContext) -> Epoch {
        let (epoch, heard) = self.answer();
        self.wake(Wake::Activities(epoch, heard), cx);
        epoch
    }

    fn line(&self, at: usize) -> Line {
        self.lines.lock().unwrap()[at].clone()
    }

    fn sessions(&self) -> usize {
        self.lines.lock().unwrap().len()
    }

    /// Opens a room, which is joined then.
    fn in_a_room(&self, name: &str, cx: &mut TestAppContext) -> Line {
        self.act(open(), cx);
        let opened = OpenRoomResponse {
            room: a_room(name),
            ticket: a_ticket(name),
        };
        self.server.answer(|asked| &mut asked.opens, Ok(opened));
        self.hear_answer(cx);
        let line = self.line(self.sessions() - 1);
        assert_eq!(line.ticket, name);
        line.joined();
        self.until(cx, |model| status(model, name) == Some(RoomStatus::Joined));
        line
    }

    fn has_left(&self, cx: &TestAppContext) -> bool {
        self.app.read_with(cx, |app, _| app.activities.has_left())
    }
}

fn open() -> Action {
    Action::Activity(ActivityAction::Open {
        channel: id(GENERAL),
        activity_id: GAME.into(),
    })
}

fn status(model: &ClientModel, room: &str) -> Option<RoomStatus> {
    let session = model.activities.sessions().get(&room_id(room))?;
    Some(session.facts.status)
}

fn has_tab(model: &ClientModel, room: &str) -> bool {
    let content = Content::Activity(room_id(room));
    model.chat.layout.find(&content).is_some()
}

fn close_tab(rig: &Rig, room: &str, cx: &mut TestAppContext) {
    let content = Content::Activity(room_id(room));
    let tab = rig.read(cx, |model| model.chat.layout.find(&content).unwrap());
    rig.act(Action::Tabs(TabAction::Close(tab)), cx);
}

fn errors(model: &ClientModel) -> Vec<String> {
    let notices = model.ui.notices.iter();
    notices.map(|notice| notice.text.clone()).collect()
}

#[gpui::test]
fn the_catalogue_is_asked_for_in_the_live_session_and_reaches_the_model(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    assert_eq!(rig.server.log(), ["1 list"]);
    let game = ActivityCatalogItem {
        id: GAME.into(),
        name: "Tic-tac-toe".into(),
        min_clients: 2,
        max_clients: 2,
    };
    rig.server
        .answer(|asked| &mut asked.lists, Ok(vec![game.clone()]));
    assert_eq!(rig.hear_answer(cx), 1);
    assert_eq!(rig.read(cx, |m| m.activities.catalogue().to_vec()), [game]);
}

#[gpui::test]
fn an_opened_room_has_its_session_started_with_its_ticket_and_closing_its_tab_leaves_it(
    cx: &mut TestAppContext,
) {
    let rig = Rig::new(cx);
    rig.server.log();
    rig.act(open(), cx);
    assert_eq!(rig.server.log(), ["1 open tic_tac_toe in 100"]);
    assert_eq!(rig.sessions(), 0);

    let opened = OpenRoomResponse {
        room: a_room("r1"),
        ticket: a_ticket("t1"),
    };
    rig.server.answer(|asked| &mut asked.opens, Ok(opened));
    assert_eq!(rig.hear_answer(cx), 1);
    let line = rig.line(0);
    assert_eq!(line.ticket, "t1");
    assert!(rig.read(cx, |m| has_tab(m, "r1")));
    assert_eq!(
        rig.read(cx, |m| status(m, "r1")),
        Some(RoomStatus::Connecting)
    );
    // The ticket that came with the room is the one used: no other was asked for.
    assert!(rig.server.log().is_empty());

    line.joined();
    rig.until(cx, |m| status(m, "r1") == Some(RoomStatus::Joined));
    let room = rig
        .app
        .read_with(cx, |app, _| app.activity_room(&room_id("r1")));
    assert_eq!(room.expect("a room to draw").activity_id(), GAME);

    close_tab(&rig, "r1", cx);
    assert_eq!(line.did(), ["leave"]);
    assert_eq!(rig.read(cx, |m| status(m, "r1")), None);
    let room = rig
        .app
        .read_with(cx, |app, _| app.activity_room(&room_id("r1")));
    assert!(room.is_none());
    assert!(!rig.has_left(cx), "its session has not ended yet");
    line.ends();
    assert!(rig.has_left(cx));
}

#[gpui::test]
fn a_listed_room_is_joined_with_a_ticket_of_its_own(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.server.log();
    rig.chat(1, ChatEvent::ActivityRoomOpened(a_room("r1")), cx);
    rig.act(Action::Activity(ActivityAction::Join(room_id("r1"))), cx);
    assert_eq!(rig.server.log(), ["1 ticket for r1"]);
    rig.server
        .answer(|asked| &mut asked.tickets, Ok(a_ticket("t7")));
    assert_eq!(rig.hear_answer(cx), 1);
    assert_eq!(rig.line(0).ticket, "t7");
    assert!(rig.read(cx, |m| has_tab(m, "r1")));
}

#[gpui::test]
fn a_refused_request_starts_no_session_and_says_why(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.act(open(), cx);
    let full = Err(refused("too_many_rooms"));
    rig.server.answer(|asked| &mut asked.opens, full);
    rig.hear_answer(cx);
    let said = rig.read(cx, errors);
    assert!(said.last().unwrap().contains("most activities"), "{said:?}");

    rig.chat(1, ChatEvent::ActivityRoomOpened(a_room("r1")), cx);
    rig.act(Action::Activity(ActivityAction::Join(room_id("r1"))), cx);
    let gone = Err(refused("room_not_found"));
    rig.server.answer(|asked| &mut asked.tickets, gone);
    rig.hear_answer(cx);
    let said = rig.read(cx, errors);
    assert_eq!(said.last().unwrap(), "Room not found");
    assert_eq!(rig.sessions(), 0);
    assert!(!rig.read(cx, |m| has_tab(m, "r1")));
}

#[gpui::test]
fn a_room_nobody_waits_for_any_more_is_let_go_of_again(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let nobodys = 9_999;
    let opened = OpenRoomResponse {
        room: a_room("r1"),
        ticket: a_ticket("t1"),
    };
    let answers = [
        Heard::Opened {
            req_id: nobodys,
            result: Ok(opened),
        },
        Heard::Ticket {
            req_id: nobodys,
            room: a_room("r2"),
            result: Ok(a_ticket("t2")),
        },
    ];
    for (at, answer) in answers.into_iter().enumerate() {
        rig.wake(Wake::Activities(1, answer), cx);
        // It had not joined, so there is nothing to leave on the server.
        assert_eq!(rig.line(at).did(), ["close"]);
    }
    assert!(rig.read(cx, |m| m.activities.sessions().is_empty()));
    let rooms = ["r1", "r2"].map(room_id);
    rig.app.read_with(cx, |app, _| {
        assert!(rooms.iter().all(|room| app.activity_room(room).is_none()));
    });
}

#[gpui::test]
fn a_new_session_leaves_the_rooms_of_the_last_and_starts_nothing_for_it(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let line = rig.in_a_room("r1", cx);
    // Still on its way when the session ends.
    rig.act(open(), cx);
    rig.server.log();

    rig.session(2, cx);
    assert_eq!(line.did(), ["leave"]);
    assert_eq!(rig.server.log(), ["2 list"]);

    let late = OpenRoomResponse {
        room: a_room("r2"),
        ticket: a_ticket("t2"),
    };
    rig.server.answer(|asked| &mut asked.opens, Ok(late));
    assert_eq!(rig.hear_answer(cx), 1);
    assert_eq!(rig.sessions(), 1);
    assert!(!rig.read(cx, |m| has_tab(m, "r2")));

    // The new session has rooms of its own.
    let line = rig.in_a_room("r3", cx);
    assert_eq!(rig.server.log(), ["2 open tic_tac_toe in 100"]);
    assert!(line.did().is_empty());
}

#[gpui::test]
fn a_disconnect_leaves_every_room(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let lines = ["r1", "r2"].map(|name| rig.in_a_room(name, cx));
    rig.chat(1, ChatEvent::SessionClosed, cx);
    assert!(lines.iter().all(|line| line.did() == ["leave"]));
    assert!(rig.read(cx, |m| !has_tab(m, "r1") && !has_tab(m, "r2")));
}

#[gpui::test]
fn a_dropped_session_is_reconnecting_and_asks_for_a_ticket_in_its_own_session(
    cx: &mut TestAppContext,
) {
    let rig = Rig::new(cx);
    let line = rig.in_a_room("r1", cx);
    rig.server.log();
    line.ends();
    rig.until(cx, |m| status(m, "r1") == Some(RoomStatus::Reconnecting));

    let asked_by = Instant::now() + PATIENCE;
    while rig.server.0.lock().unwrap().tickets.is_empty() {
        assert!(Instant::now() < asked_by, "no ticket was asked for");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rig.server.log(), ["1 ticket for r1"]);
    rig.server
        .answer(|asked| &mut asked.tickets, Ok(a_ticket("t2")));
    while rig.sessions() < 2 {
        assert!(Instant::now() < asked_by, "no session was opened");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rig.line(1).ticket, "t2");
    rig.line(1).joined();
    rig.until(cx, |m| status(m, "r1") == Some(RoomStatus::Joined));
}

#[gpui::test]
fn busy_and_the_reason_of_the_end_reach_the_model(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let line = rig.in_a_room("r1", cx);
    let room = rig
        .app
        .read_with(cx, |app, _| app.activity_room(&room_id("r1")));
    room.unwrap().set_busy(true);
    let facts = |m: &ClientModel| m.activities.sessions()[&room_id("r1")].facts.clone();
    rig.until(cx, |m| facts(m).busy);
    line.says(json!({ "t": "closed", "reason": "forced" }));
    rig.until(cx, |m| facts(m).status == RoomStatus::Closed);
    assert_eq!(rig.read(cx, facts).close_reason.as_deref(), Some("forced"));
    assert!(rig.read(cx, |m| has_tab(m, "r1")), "it says why");
}

#[gpui::test]
fn a_room_that_goes_from_the_list_is_over(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.in_a_room("r1", cx);
    rig.chat(1, ChatEvent::ActivityRoomOpened(a_room("r1")), cx);
    assert_eq!(rig.read(cx, |m| status(m, "r1")), Some(RoomStatus::Joined));
    let closed = ActivityRoomClosed {
        room_id: room_id("r1"),
        channel_id: id(GENERAL),
    };
    rig.chat(1, ChatEvent::ActivityRoomClosed(closed), cx);
    rig.until(cx, |m| status(m, "r1") == Some(RoomStatus::Closed));
}

#[gpui::test]
fn ending_a_room_is_asked_of_the_server_and_a_refusal_is_said(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.in_a_room("r1", cx);
    rig.server.log();
    rig.act(Action::Activity(ActivityAction::AskEnd(room_id("r1"))), cx);
    assert!(rig.server.log().is_empty(), "the question comes first");
    rig.act(Action::ConfirmDialog, cx);
    assert_eq!(rig.server.log(), ["1 end r1"]);
    let refusal = Err(refused("something else"));
    rig.server.answer(|asked| &mut asked.ends, refusal);
    assert_eq!(rig.hear_answer(cx), 1);
    let said = rig.read(cx, errors);
    assert_eq!(said.last().unwrap(), "refused: something else");
}

#[gpui::test]
fn a_video_is_given_to_the_room_and_its_answer_told(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let line = rig.in_a_room("r1", cx);
    let add = |req_id, room| ActivityEffect::AddVideo {
        req_id,
        room: room_id(room),
        video_id: "dQw4w9WgXcQ".into(),
        title: None,
    };
    let perform = |effect, cx: &mut TestAppContext| {
        rig.app
            .update(cx, |app, _| app.carry_out_activities(vec![(1, effect)]));
    };
    let result = || match rig.answer() {
        (1, Heard::VideoAdded { req_id, result }) => (req_id, result),
        _ => panic!("something else was told"),
    };

    perform(add(71, "r1"), cx);
    let sent_by = Instant::now() + PATIENCE;
    while line.did() != ["send"] {
        assert!(Instant::now() < sent_by, "nothing was sent");
        std::thread::sleep(Duration::from_millis(5));
    }
    line.says(json!({ "t": "ok", "id": 1, "generation": 2 }));
    assert_eq!(result(), (71, Ok(())));

    perform(add(72, "elsewhere"), cx);
    assert_eq!(result(), (72, Err(NO_ROOM_TEXT.to_owned())));
}

#[gpui::test]
fn a_surface_is_told_once_that_its_room_is_over(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let line = rig.in_a_room("r1", cx);
    let other = rig.in_a_room("r2", cx);
    let told = Rc::<RefCell<Vec<&str>>>::default();
    let register = |name: &'static str, room: &str, cx: &mut TestAppContext| {
        let told = Rc::clone(&told);
        rig.app.update(cx, |app, _| {
            app.register_activity_surface(&room_id(room), move || told.borrow_mut().push(name))
        })
    };
    let _first = register("first", "r1", cx);
    let dropped = register("dropped", "r1", cx);
    let _second = register("second", "r2", cx);
    drop(dropped);
    assert!(told.borrow().is_empty());

    line.says(json!({ "t": "closed", "reason": "empty" }));
    rig.until(cx, |m| status(m, "r1") == Some(RoomStatus::Closed));
    assert_eq!(told.take(), ["first"]);
    let _late = register("late", "r1", cx);
    assert_eq!(told.take(), ["late"]);
    close_tab(&rig, "r1", cx);
    assert!(told.borrow().is_empty());

    // One that is left hears of it too, and so does one whose room never was.
    rig.chat(1, ChatEvent::SessionClosed, cx);
    assert_eq!(other.did(), ["leave"]);
    assert_eq!(told.take(), ["second"]);
    let _nowhere = register("nowhere", "r2", cx);
    assert_eq!(told.take(), ["nowhere"]);
}

#[gpui::test]
fn what_a_surface_says_of_its_sound_and_fullscreen_reaches_the_model(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    rig.in_a_room("r1", cx);
    let room = room_id("r1");
    let audible = |m: &ClientModel| m.activities.sessions()[&room_id("r1")].audible;
    let fills = |m: &ClientModel| m.activities.fullscreen(HostWindow::Main).is_some();
    for on in [true, false] {
        rig.app.update(cx, |app, cx| {
            app.activity_audible(&room, on, cx);
            app.activity_fullscreen(&room, on, cx);
        });
        assert_eq!(rig.read(cx, audible), on);
        assert_eq!(rig.read(cx, fills), on);
    }
}

/// Closes the window, and lets the program look whether it can go.
fn close_window(rig: &Rig, cx: &mut TestAppContext) {
    let may_close = rig.app.update(cx, |app, cx| {
        app.exit_ready = false;
        app.begin_quit(cx)
    });
    assert!(!may_close);
    cx.run_until_parked();
}

fn looks_again(rig: &Rig, cx: &mut TestAppContext) -> bool {
    cx.executor().advance_clock(Duration::from_millis(20));
    cx.run_until_parked();
    rig.app.read_with(cx, |app, _| app.exit_ready)
}

#[gpui::test]
fn a_closed_window_leaves_every_room_and_waits_for_their_sessions_to_end(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let lines = ["r1", "r2"].map(|name| rig.in_a_room(name, cx));
    rig.act(open(), cx);
    // Whatever draws a room can hold on to it for longer than that.
    let _drawn = rig
        .app
        .read_with(cx, |app, _| app.activity_room(&room_id("r1")));
    close_window(&rig, cx);
    assert!(lines.iter().all(|line| line.did() == ["leave"]));
    assert!(!looks_again(&rig, cx));
    lines[0].ends();
    assert!(!looks_again(&rig, cx), "one is still being left");
    lines[1].ends();
    assert!(looks_again(&rig, cx));

    // A room that was still being opened is not gone into on the way out.
    let late = OpenRoomResponse {
        room: a_room("r3"),
        ticket: a_ticket("t3"),
    };
    rig.server.answer(|asked| &mut asked.opens, Ok(late));
    rig.hear_answer(cx);
    assert_eq!(rig.sessions(), 2);
}

#[gpui::test]
fn a_room_whose_session_does_not_end_holds_the_way_out_up_for_a_moment_only(
    cx: &mut TestAppContext,
) {
    let rig = Rig::new(cx);
    let _line = rig.in_a_room("r1", cx);
    let started = Instant::now();
    close_window(&rig, cx);
    while !looks_again(&rig, cx) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let took = started.elapsed();
    // The rest is for a machine that is busy.
    let longest = LEAVE_WAIT_LIMIT + Duration::from_secs(2);
    assert!((LEAVE_WAIT_LIMIT..longest).contains(&took), "{took:?}");
}

#[gpui::test]
fn an_end_without_a_closed_window_leaves_the_rooms_too(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let line = rig.in_a_room("r1", cx);
    let started = Instant::now();
    rig.app.update(cx, |app, _| app.on_app_quit());
    assert_eq!(line.did(), ["leave"]);
    assert!(started.elapsed() < LEAVE_WAIT_LIMIT + Duration::from_secs(2));
}

#[gpui::test]
fn a_restart_waits_for_the_rooms_to_be_left(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let line = rig.in_a_room("r1", cx);
    let ending = line.clone();
    let server = std::thread::spawn(move || {
        while ending.did() != ["leave"] {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(300));
        ending.ends();
    });
    let took = rig.app.update(cx, |app, cx| {
        app.trigger_restart(cx);
        let started = Instant::now();
        app.on_app_quit();
        assert!(app.activities.has_left());
        started.elapsed()
    });
    assert!(took < RESTART_WAIT_LIMIT, "{took:?}");
    server.join().unwrap();
}
