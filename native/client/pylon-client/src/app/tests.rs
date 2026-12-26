//! The program around the model, with the cores, the desktop and the keyring replaced by recorders:
//! no window of a desktop, no bus, no keyring, no network.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Mutex, atomic::AtomicBool},
};

use gpui::{
    AnyWindowHandle, App, AppContext as _, DevicePixels, Entity, IntoElement, Render, Size,
    TestAppContext, WindowHandle, div, size,
};
use pylon_call_api::{CallState, EventLink, SignInError, WindowBounds};
use pylon_chat_api::{
    Attachment, AttachmentKind, ChatCommand, Message, MessageId, MessageKind, NO_SESSION,
    PresenceKind, RequestError, UploadSource,
};
use pylon_client_host::{
    instance::FocusRequest,
    keychain::CredentialWrite,
    notifications::{Closed, NotificationEvent, NotificationRequest},
    tray,
};
use pylon_client_state::{
    ChatAction, DeskAction, DesktopRequest, FileAction, MeAction, TabAction, TimeZone, TrayVoice,
    chat::layout::Content, files::Viewer, profile::ClearAfter,
};

use super::{
    services::Credentials,
    stored::{FileWriter, read_stored},
    testing::Folder,
    *,
};
use crate::fixture::apply_fixture;

const START_MS: u64 = 1_700_000_000_000;
const EPOCH: Epoch = 1;
const GENERAL: u64 = 100;
const DIRECT: u64 = 200;
const MIA: u64 = 2;

// ── The recorders ──────────────────────────────────────────────────────────

/// Everything the program did, one line each, in one order for all of its services.
#[derive(Clone, Default)]
struct Done(Rc<RefCell<Vec<String>>>);

impl Done {
    fn add(&self, line: impl Into<String>) {
        self.0.borrow_mut().push(line.into());
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.borrow_mut())
    }
}

#[derive(Default)]
struct Keys {
    /// `None`: this desktop has no keyring.
    held: Option<HashMap<String, (String, Vec<u8>)>>,
    idle: Option<Duration>,
}

struct RecordedServices {
    done: Done,
    keys: Rc<RefCell<Keys>>,
}

const KEYRING_TAKES: Duration = Duration::from_millis(30);

impl RecordedServices {
    /// An answer of the keyring, which takes a while to come.
    fn answer<T: 'static>(
        &self,
        what: String,
        cx: &mut App,
        answer: impl FnOnce(&mut HashMap<String, (String, Vec<u8>)>) -> T + 'static,
    ) -> Task<Result<T, String>> {
        self.done.add(format!("{what} asked"));
        let (done, keys) = (self.done.clone(), Rc::clone(&self.keys));
        cx.spawn(async move |cx| {
            cx.background_executor().timer(KEYRING_TAKES).await;
            done.add(format!("{what} done"));
            let mut keys = keys.borrow_mut();
            keys.held.as_mut().map(answer).ok_or("no keyring".into())
        })
    }
}

impl Services for RecordedServices {
    fn notify(&mut self, request: NotificationRequest, _: &mut App) {
        self.done.add(format!("notify {}", request.key));
    }

    fn close_notification(&mut self, key: &str, _: &mut App) {
        self.done.add(format!("close {key}"));
    }

    fn set_badge(&mut self, count: u32) {
        self.done.add(format!("badge {count}"));
    }

    fn set_flashing(&mut self, on: bool) {
        self.done.add(format!("flash {on}"));
    }

    fn set_tray(&mut self, state: tray::TrayState) {
        self.done
            .add(format!("tray {:?} {}", state.voice, state.unread));
    }

    fn set_system_awake(&mut self, on: bool) {
        if on {
            self.done.add("awake");
        }
    }

    fn open_file(&mut self, path: &Path, _: &mut App) {
        self.done.add(format!("open {}", path.display()));
    }

    fn idle_for(&self) -> Option<Duration> {
        self.keys.borrow().idle
    }

    fn write_password(
        &mut self,
        write: &CredentialWrite,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let write = write.clone();
        self.answer(format!("write {}", write.key), cx, move |held| {
            let password = write.password.expose().as_bytes().to_vec();
            held.insert(write.key, (write.username, password));
        })
    }

    fn read_password(&mut self, key: &str, cx: &mut App) -> Task<Result<Credentials, String>> {
        let key = key.to_owned();
        self.answer(format!("read {key}"), cx, move |held| {
            held.get(&key).cloned()
        })
    }

    fn delete_password(&mut self, key: &str, cx: &mut App) -> Task<Result<(), String>> {
        let key = key.to_owned();
        self.answer(format!("delete {key}"), cx, move |held| {
            held.remove(&key);
        })
    }

    fn stop(self: Box<Self>) -> Option<JoinHandle<()>> {
        self.done.add("services stopped");
        None
    }
}

/// A core that only notes its commands. The trait asks for one that any thread can use.
#[derive(Clone)]
struct Told<T>(Arc<Mutex<Vec<T>>>);

impl<T> Told<T> {
    fn take(&self) -> Vec<T> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl ClientCore for Told<ClientCommand> {
    fn send(&self, command: ClientCommand) {
        self.0.lock().unwrap().push(command);
    }
}

impl ChatCore for Told<(Epoch, ChatCommand)> {
    fn send(&self, epoch: Epoch, command: ChatCommand) {
        self.0.lock().unwrap().push((epoch, command));
    }
}

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

struct Program {
    app: Entity<ClientApp>,
    window: WindowHandle<Blank>,
    done: Done,
    keys: Rc<RefCell<Keys>>,
    calls: Told<ClientCommand>,
    chat: Told<(Epoch, ChatCommand)>,
}

impl Program {
    /// On a fixture.
    fn on(preset: &str, cx: &mut TestAppContext) -> Self {
        let mut model = ClientModel::new_at(Instant::now(), START_MS);
        apply_fixture(&mut model, preset, Instant::now(), START_MS).unwrap();
        let _ = model.host(HostChange::Notifications(true), Instant::now());
        let window = cx.add_window(|_, _| Blank);
        let (done, keys) = (Done::default(), Rc::<RefCell<Keys>>::default());
        let (calls, chat) = (Told(Arc::default()), Told(Arc::default()));
        let services = Box::new(RecordedServices {
            done: done.clone(),
            keys: Rc::clone(&keys),
        });
        let app = cx.new(|cx| {
            let mut app = ClientApp::new_for_test(model, cx);
            app.core = Some(Arc::new(calls.clone()));
            app.chat = Some(Arc::new(chat.clone()));
            app.desk = Desk::new(services, Some(window.into()), None).logged();
            app
        });
        Self {
            app,
            window,
            done,
            keys,
            calls,
            chat,
        }
    }

    /// On a fixture with its own cores, as the program starts one.
    fn on_its_own_cores(preset: &str, cx: &mut TestAppContext) -> Self {
        let program = Self::on(preset, cx);
        program.app.update(cx, |app, cx| {
            let (wake_tx, wake_rx) = unbounded_channel();
            let (core, chat) = fixture_cores(&app.model, START_MS, &wake_tx);
            app.core = Some(core);
            app.chat = Some(chat);
            app.start_background_tasks(wake_rx, cx);
        });
        cx.run_until_parked();
        program
    }

    fn act(&self, action: Action, cx: &mut TestAppContext) {
        self.app.update(cx, |app, cx| app.act(action, cx));
        cx.run_until_parked();
    }

    fn wake(&self, batch: Vec<Wake>, cx: &mut TestAppContext) {
        self.app
            .update(cx, |app, cx| app.process_wake_batch(batch, cx));
        cx.run_until_parked();
    }

    fn hear(&self, event: ChatEvent, cx: &mut TestAppContext) {
        self.wake(vec![Wake::Chat(EPOCH, Box::new(event))], cx);
    }

    fn desktop(&self, event: DesktopEvent, cx: &mut TestAppContext) {
        self.wake(vec![Wake::Desktop(event)], cx);
    }

    fn read<T>(&self, cx: &TestAppContext, read: impl FnOnce(&ClientModel) -> T) -> T {
        self.app.read_with(cx, |app, _| read(app.model()))
    }

    fn requests(&self, cx: &TestAppContext) -> Vec<Value> {
        self.app.read_with(cx, |app, _| {
            app.desk.log.iter().flatten().cloned().collect()
        })
    }

    /// Lets the keyring answer once.
    fn keyring_answers(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(KEYRING_TAKES);
        cx.run_until_parked();
    }
}

fn message(channel: u64, id: u64, content: &str) -> Message {
    Message {
        id: MessageId::from(id),
        channel_id: channel.into(),
        author_id: MIA.into(),
        kind: MessageKind::Default,
        content: content.to_owned(),
        timestamp_ms: START_MS,
        edited_timestamp_ms: None,
        mentions: Vec::new(),
        mention_everyone: false,
        attachments: Vec::new(),
        embeds: Vec::new(),
        poll: None,
        other_interactable: false,
        reactions: Vec::new(),
        reply: None,
        call_duration_ms: None,
        activity: None,
        label: None,
        missed_call: false,
    }
}

fn names(commands: &[(Epoch, ChatCommand)]) -> Vec<String> {
    commands
        .iter()
        .map(|(epoch, command)| {
            let text = format!("{command:?}");
            let name = text.split([' ', '{', '(']).next().unwrap_or_default();
            format!("{epoch} {name}")
        })
        .collect()
}

// ── Outcomes ───────────────────────────────────────────────────────────────

/// A request in the words the recorder uses. The window's own are not among them.
fn as_done(request: &DesktopRequest) -> Option<String> {
    Some(match request {
        DesktopRequest::Notify(spec) => format!("notify {}", spec.key),
        DesktopRequest::CloseNotification { key } => format!("close {key}"),
        DesktopRequest::Badge(count) => format!("badge {count}"),
        DesktopRequest::Flash(on) => format!("flash {on}"),
        DesktopRequest::Tray(state) => {
            let voice = match state.voice {
                TrayVoice::Idle => tray::VoiceState::Idle,
                TrayVoice::Talking => tray::VoiceState::Talking,
                TrayVoice::Muted => tray::VoiceState::Muted,
                TrayVoice::Deafened => tray::VoiceState::Deafened,
            };
            format!("tray {voice:?} {}", state.unread)
        }
        _ => return None,
    })
}

#[gpui::test]
fn everything_an_outcome_asks_for_is_done_in_its_order(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    // What the model asks for, from a twin that hears the same.
    let mut twin = program.read(cx, ClientModel::clone);
    let now = Instant::now();
    let events = [
        ChatEvent::MessageCreated(message(DIRECT, 9100, "hello")),
        ChatEvent::MessageCreated(Message {
            mentions: vec![1.into()],
            ..message(GENERAL, 9101, "<@1> look")
        }),
    ];
    let mut asked = Outcome::default();
    for event in events.clone() {
        asked.then(twin.chat_event(EPOCH, event, now));
    }
    asked.then(twin.act(Action::Tabs(TabAction::OpenChat(DIRECT.into())), now));

    program.done.take();
    let batch = events.map(|event| Wake::Chat(EPOCH, Box::new(event)));
    program.wake(batch.into(), cx);
    program.act(Action::Tabs(TabAction::OpenChat(DIRECT.into())), cx);

    let wanted: Vec<String> = asked.desktop.iter().filter_map(as_done).collect();
    for kind in ["notify dm:200", "notify mention:100", "badge", "tray"] {
        assert!(wanted.iter().any(|line| line.starts_with(kind)), "{kind}");
    }
    assert_eq!(program.done.take(), wanted);
    assert!(!asked.chat.is_empty());
    assert_eq!(names(&program.chat.take()), names(&asked.chat));
    assert_eq!(
        format!("{:?}", program.calls.take()),
        format!("{:?}", asked.commands)
    );
}

#[gpui::test]
fn the_window_gets_the_title_the_model_gives(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    program.wake(
        vec![Wake::Core(ClientEvent::Account(AccountState::SignedOut(
            None,
        )))],
        cx,
    );
    let window: AnyWindowHandle = program.window.into();
    let title = cx
        .update_window(window, |_, window, _| window.window_title())
        .unwrap();
    assert_eq!(title, "Pylon");
}

#[gpui::test]
fn an_idle_reading_is_answered_and_what_follows_is_done(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    let read_idle = |program: &Program, cx: &mut TestAppContext| {
        program.app.update(cx, |app, cx| {
            app.noted.desktop.push(DesktopRequest::ReadIdle);
            app.finish_outcomes(Changed::EMPTY, Vec::new(), None, cx);
        });
        program.read(cx, |model| model.host.idle).unwrap()
    };
    program.keys.borrow_mut().idle = Some(Duration::from_secs(77));
    assert_eq!(read_idle(&program, cx), Duration::from_secs(77));
    assert!(program.chat.take().is_empty());

    // Long enough to be away, which the server is told.
    program.keys.borrow_mut().idle = Some(Duration::from_secs(3600));
    read_idle(&program, cx);
    assert_eq!(names(&program.chat.take()), ["1 SetPresence"]);

    // This desktop does not say: our own window counts.
    program.keys.borrow_mut().idle = None;
    program.app.update(cx, |app, _| app.input_seen());
    assert!(read_idle(&program, cx) < Duration::from_secs(60));
}

#[gpui::test]
fn the_zone_reaches_the_model_and_another_one_redraws_the_chat(cx: &mut TestAppContext) {
    let program = Program::on("chat", cx);
    let [east, west] = ["EST5", "PST8"].map(|zone| TimeZone::posix(zone).unwrap());
    let system = Rc::new(RefCell::new(east.clone()));
    // What the start tells the model.
    let mut clock = Clock::with_zone({
        let system = Rc::clone(&system);
        move || Ok(system.borrow().clone())
    });
    program.app.update(cx, |app, cx| {
        for change in clock.read() {
            app.host(change, cx);
        }
        app.clock = clock;
        // The minutes are counted by the program's own loops.
        app.start_background_tasks(unbounded_channel().1, cx);
    });
    // The first tick brings the fixture from its own day to this one.
    cx.executor().advance_clock(MODEL_TICK_INTERVAL);
    cx.run_until_parked();
    let last_time = |cx: &TestAppContext| {
        let rows = dump(&program, cx)["panes"][0]["chat"]["rows"].clone();
        rows.as_array().unwrap().last().unwrap()["time"].clone()
    };
    assert_eq!(program.read(cx, |model| model.host.zone.clone()), east);
    let in_the_east = last_time(cx);

    let feed_changes = Rc::new(RefCell::new(0));
    let counted = Rc::clone(&feed_changes);
    let _subscription = cx.update(|cx| {
        cx.subscribe(&program.app, move |_, changed: &ModelChanged, _| {
            *counted.borrow_mut() += usize::from(changed.0.intersects(Changed::CHAT_FEED));
        })
    });
    let a_minute = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(CLOCK_READ_INTERVAL);
        cx.run_until_parked();
    };
    a_minute(cx);
    assert_eq!(*feed_changes.borrow(), 0, "the same zone changes nothing");

    *system.borrow_mut() = west.clone();
    a_minute(cx);
    assert_eq!(program.read(cx, |model| model.host.zone.clone()), west);
    assert_eq!(*feed_changes.borrow(), 1);
    assert_ne!(last_time(cx), in_the_east);
}

#[gpui::test]
fn the_system_is_kept_awake_while_the_settings_say_so(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    program.act(Action::CloseMenu, cx);
    assert!(!program.done.take().contains(&"awake".to_owned()));
    let mut settings = program.read(cx, |model| (*model.core.settings).clone());
    settings.general.keep_system_awake = true;
    program.wake(
        vec![Wake::Core(ClientEvent::Settings(Arc::new(settings)))],
        cx,
    );
    assert!(program.done.take().contains(&"awake".to_owned()));
}

/// A supervisor that kept the token would have the next worker sign them in again.
#[gpui::test]
fn the_supervisor_is_told_of_a_sign_out_and_not_of_a_sign_in_that_failed(cx: &mut TestAppContext) {
    let program = Program::on("bookmarks", cx);
    let told = Rc::new(RefCell::new(0));
    let telling = Rc::clone(&told);
    program.app.update(cx, |app, _| {
        app.tell_signed_out = Box::new(move || *telling.borrow_mut() += 1);
    });
    let online = || AccountState::Online {
        me: 1.into(),
        server: "test.local".into(),
        link: EventLink::Connected,
    };
    let failed = || AccountState::SignedOut(Some(SignInError::WrongPassword));
    for (after, state) in [
        // As the core starts, before it resumes the session of the worker before.
        (0, AccountState::SignedOut(None)),
        (0, AccountState::SigningIn),
        (0, failed()),
        // Given up while it was going on.
        (0, AccountState::SigningIn),
        (1, AccountState::SignedOut(None)),
        (1, AccountState::SigningIn),
        (1, online()),
        (2, AccountState::SignedOut(None)),
        // The server ended the session: its token is worth nothing.
        (2, online()),
        (3, failed()),
    ] {
        let what = format!("{state:?}");
        program.wake(vec![Wake::Core(ClientEvent::Account(state))], cx);
        assert_eq!(*told.borrow(), after, "after {what}");
    }
}

// ── Files and the way out ──────────────────────────────────────────────────

/// A program in a call that saves its files in `folder`, and the file its call is kept in.
fn in_a_kept_call(folder: &Folder, cx: &mut TestAppContext) -> (Program, PathBuf) {
    let file = folder.0.join("client-active-call.json");
    let program = Program::on("in-call", cx);
    program.app.update(cx, |app, _| {
        app.desk.files = Some(FileWriter::start(&folder.0));
        app.state_file = Some(file.clone());
        app.exit_ready = false;
    });
    (program, file)
}

#[gpui::test]
fn the_call_kept_for_a_restart_is_the_last_one_told(cx: &mut TestAppContext) {
    let folder = Folder::new("call-order");
    let (program, file) = in_a_kept_call(&folder, cx);
    for round in 0..50 {
        let muted = round % 2 == 1;
        program.app.update(cx, |app, _| {
            // Changed again before what was told first can be on the disk.
            app.model.core.call.muted = !muted;
            app.sync_call_file();
            app.model.core.call.muted = muted;
            app.sync_call_file();
            assert!(app.desk.save_all(Duration::from_secs(5)));
        });
        let saved = ClientActiveCall::read(&file).expect("a call is on the disk");
        assert_eq!(saved.call.muted, muted, "in round {round}");
    }
}

#[gpui::test]
fn a_call_that_was_left_is_not_kept_for_a_restart(cx: &mut TestAppContext) {
    let folder = Folder::new("call-left");
    let (program, file) = in_a_kept_call(&folder, cx);
    let in_the_call = program.read(cx, |model| model.core.call.clone());
    for round in 0..50 {
        program.app.update(cx, |app, _| {
            app.model.core.call = in_the_call.clone();
            app.sync_call_file();
            app.model.core.call = CallState::default();
            app.sync_call_file();
            assert!(app.desk.save_all(Duration::from_secs(5)));
        });
        assert!(ClientActiveCall::read(&file).is_none(), "in round {round}");
    }
    assert!(folder.names().is_empty(), "{:?}", folder.names());
}

#[gpui::test]
fn a_quit_takes_the_kept_call_away_also_when_it_was_only_just_told(cx: &mut TestAppContext) {
    let folder = Folder::new("call-quit");
    let (program, file) = in_a_kept_call(&folder, cx);
    program.app.update(cx, |app, _| {
        app.sync_call_file();
        app.on_app_quit();
    });
    assert!(ClientActiveCall::read(&file).is_none());
}

#[gpui::test]
fn quitting_saves_the_draft_and_the_tabs_and_leaves_the_desktop(cx: &mut TestAppContext) {
    let folder = Folder::new("quit");
    let program = Program::on("channels", cx);
    program.app.update(cx, |app, _| {
        app.desk.files = Some(FileWriter::start(&folder.0));
        app.exit_ready = false;
    });
    program.act(Action::Tabs(TabAction::OpenChat(GENERAL.into())), cx);
    let tab = program.read(cx, |m| m.chat.layout.active_tab().unwrap().id);
    program.act(Action::Tabs(TabAction::Pin(tab)), cx);
    program.hear(
        ChatEvent::MessageCreated(message(DIRECT, 9100, "hello")),
        cx,
    );
    program.act(
        Action::Chat(ChatAction::Typed {
            channel: GENERAL.into(),
            text: "not sent yet".into(),
        }),
        cx,
    );
    program.done.take();
    program.calls.take();

    let may_close = program.app.update(cx, |app, cx| app.begin_quit(cx));
    cx.run_until_parked();

    assert!(!may_close, "the way out takes a moment");
    let done = program.done.take();
    let closed = done.iter().position(|line| line == "close dm:200");
    let stopped = done.iter().position(|line| line == "services stopped");
    assert!(closed.is_some() && closed < stopped, "{done:?}");
    assert!(matches!(
        &program.calls.take()[..],
        [.., ClientCommand::Shutdown]
    ));
    let stored = read_stored(&folder.0);
    let drafts: Vec<_> = stored.drafts.0.values().flatten().collect();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].1.text, "not sent yet");
    let tabs = &stored.layouts["pylon.example:8443"].panes[0].tabs;
    assert_eq!(tabs[..], [Some(Content::Chat(GENERAL.into()))]);
}

#[gpui::test]
fn ending_without_a_closed_window_saves_too(cx: &mut TestAppContext) {
    let folder = Folder::new("ended");
    let program = Program::on("channels", cx);
    program.app.update(cx, |app, _| {
        app.desk.files = Some(FileWriter::start(&folder.0));
    });
    program.act(
        Action::Chat(ChatAction::Typed {
            channel: GENERAL.into(),
            text: "half a thought".into(),
        }),
        cx,
    );
    program.app.update(cx, |app, _| app.on_app_quit());
    assert_eq!(read_stored(&folder.0).drafts.0.len(), 1);
    assert!(program.done.take().contains(&"services stopped".to_owned()));
}

/// A core that ends once it is told to, `takes` later, and never when that is `None`.
struct EndingCore {
    told: Told<ClientCommand>,
    shutdown: std::sync::mpsc::Sender<()>,
}

impl EndingCore {
    fn run(program: &Program, takes: Option<Duration>, cx: &mut TestAppContext) -> Arc<AtomicBool> {
        let (shutdown, told_to_end) = std::sync::mpsc::channel();
        let ended = Arc::new(AtomicBool::new(false));
        let ended_by = Arc::clone(&ended);
        let thread = std::thread::spawn(move || {
            let _ = told_to_end.recv();
            match takes {
                Some(takes) => std::thread::sleep(takes),
                // Until the program is gone, and its core's sender with it.
                None => while told_to_end.recv().is_ok() {},
            }
            ended_by.store(true, Ordering::Release);
        });
        let core = Self {
            told: program.calls.clone(),
            shutdown,
        };
        program.app.update(cx, |app, _| {
            app.core = Some(Arc::new(core));
            app.core_thread = Some(thread);
        });
        ended
    }
}

impl ClientCore for EndingCore {
    fn send(&self, command: ClientCommand) {
        if matches!(command, ClientCommand::Shutdown) {
            let _ = self.shutdown.send(());
        }
        ClientCore::send(&self.told, command);
    }
}

#[gpui::test]
fn turning_video_on_ends_the_core_first_and_leaves_the_call_to_the_next_worker(
    cx: &mut TestAppContext,
) {
    let folder = Folder::new("video-on");
    let file = folder.0.join("client-active-call.json");
    let program = Program::on("in-call", cx);
    let ended = EndingCore::run(&program, Some(Duration::from_millis(200)), cx);
    program.app.update(cx, |app, _| {
        app.exit_ready = false;
        app.state_file = Some(file.clone());
        app.sync_call_file();
    });
    cx.run_until_parked();
    let saved = ClientActiveCall::read(&file).expect("the call is on the disk");
    program.calls.take();

    let (at_exit, took) = program.app.update(cx, |app, cx| {
        app.trigger_turn_video_on(cx);
        let started = Instant::now();
        app.on_app_quit();
        (ended.load(Ordering::Acquire), started.elapsed())
    });
    assert!(at_exit, "the program would have gone before its core");
    assert!(took < RESTART_WAIT_LIMIT, "{took:?}");
    assert!(matches!(
        &program.calls.take()[..],
        [ClientCommand::Shutdown]
    ));
    // What the core says of its end, and a closed window, change none of it.
    program.wake(
        vec![
            Wake::Core(ClientEvent::Call(CallState::default())),
            Wake::Core(ClientEvent::Ended),
            Wake::CoreExited,
        ],
        cx,
    );
    let status = program.app.update(cx, |app, cx| {
        assert!(app.begin_quit(cx), "the window may close at once");
        app.exit_code.load(Ordering::Acquire)
    });
    cx.run_until_parked();
    assert_eq!(status, RESTART_NORMAL_EXIT_CODE);
    assert_eq!(ClientActiveCall::read(&file), Some(saved));
}

#[gpui::test]
fn turning_video_on_gives_up_a_core_that_does_not_end(cx: &mut TestAppContext) {
    let program = Program::on("in-call", cx);
    let ended = EndingCore::run(&program, None, cx);
    let took = program.app.update(cx, |app, cx| {
        app.trigger_turn_video_on(cx);
        let started = Instant::now();
        app.on_app_quit();
        started.elapsed()
    });
    assert!(!ended.load(Ordering::Acquire));
    // The rest is for a machine that is busy.
    let longest = RESTART_WAIT_LIMIT + Duration::from_secs(2);
    assert!((RESTART_WAIT_LIMIT..longest).contains(&took), "{took:?}");
    let status = program
        .app
        .read_with(cx, |app, _| app.exit_code.load(Ordering::Acquire));
    assert_eq!(status, RESTART_NORMAL_EXIT_CODE);
}

#[gpui::test]
fn the_windows_place_is_saved_once_it_rests_and_at_the_close(cx: &mut TestAppContext) {
    let at = |width| WindowBounds {
        x: 0,
        y: 0,
        width,
        height: 600,
        maximized: false,
    };
    let saved = |program: &Program| -> Vec<u32> {
        let commands = program.calls.take();
        let widths = commands.iter().filter_map(|command| match command {
            ClientCommand::SetWindowBounds(Some(bounds)) => Some(bounds.width),
            _ => None,
        });
        widths.collect()
    };
    let program = Program::on("channels", cx);
    let moved = |width, cx: &mut TestAppContext| {
        program
            .app
            .update(cx, |app, cx| app.window_moved(Some(at(width)), cx));
    };
    for width in [800, 810, 820] {
        moved(width, cx);
        cx.executor().advance_clock(Duration::from_millis(300));
    }
    assert!(saved(&program).is_empty(), "it was still being moved");
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(saved(&program), [820]);

    moved(900, cx);
    program.app.update(cx, |app, cx| {
        app.exit_ready = false;
        app.begin_quit(cx)
    });
    assert_eq!(saved(&program), [900]);

    let program = Program::on("channels", cx);
    let mut settings = program.read(cx, |model| (*model.core.settings).clone());
    settings.general.retain_window_bounds = false;
    program.wake(
        vec![Wake::Core(ClientEvent::Settings(Arc::new(settings)))],
        cx,
    );
    program
        .app
        .update(cx, |app, cx| app.window_moved(Some(at(700)), cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(saved(&program).is_empty(), "the settings say not to");
}

// ── What the desktop tells ─────────────────────────────────────────────────

fn clicked(key: &str, token: Option<&str>) -> DesktopEvent {
    DesktopEvent::Notification(NotificationEvent::Clicked {
        key: key.into(),
        target: None,
        activation_token: token.map(str::to_owned),
    })
}

fn active_content(program: &Program, cx: &TestAppContext) -> Content {
    program.read(cx, |m| m.chat.layout.active_tab().unwrap().content.clone())
}

fn activations(program: &Program, cx: &TestAppContext) -> Vec<bool> {
    program
        .requests(cx)
        .iter()
        .filter(|request| request["request"] == "activate_window")
        .map(|request| request["with_token"].as_bool().unwrap())
        .collect()
}

#[gpui::test]
fn a_clicked_notification_opens_its_chat_and_brings_the_window(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    // There is no compositor here to take a token.
    program.app.update(cx, |app, _| app.desk.window = None);
    program.hear(
        ChatEvent::MessageCreated(message(DIRECT, 9100, "hello")),
        cx,
    );
    program.desktop(clicked("dm:200", Some("a-token")), cx);
    assert_eq!(active_content(&program, cx), Content::Chat(DIRECT.into()));
    program.act(Action::Desk(DeskAction::OpenWindow), cx);
    assert_eq!(
        activations(&program, cx),
        [true, false],
        "a token is used for the one window it was given for"
    );
}

#[gpui::test]
fn a_notification_that_is_gone_opens_nothing_any_more(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    program.hear(
        ChatEvent::MessageCreated(message(DIRECT, 9100, "hello")),
        cx,
    );
    let before = active_content(&program, cx);
    program.desktop(
        DesktopEvent::Notification(NotificationEvent::Closed {
            key: "dm:200".into(),
            why: Closed::Expired,
        }),
        cx,
    );
    program.desktop(clicked("dm:200", None), cx);
    assert_eq!(active_content(&program, cx), before);
}

#[gpui::test]
fn whether_notifications_can_be_shown_reaches_the_model(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    for on in [false, true] {
        program.desktop(
            DesktopEvent::Notification(NotificationEvent::Available(on)),
            cx,
        );
        assert_eq!(program.read(cx, |model| model.host.notifications), on);
    }
}

#[gpui::test]
fn the_trays_entries_are_the_calls_own_actions(cx: &mut TestAppContext) {
    let program = Program::on("in-call", cx);
    program.calls.take();
    program.desktop(DesktopEvent::Tray(TrayEvent::ToggleMute), cx);
    program.desktop(DesktopEvent::Tray(TrayEvent::ToggleDeafen), cx);
    let calls = format!("{:?}", program.calls.take());
    assert!(calls.contains("SetMuted(true)"), "{calls}");
    assert!(calls.contains("SetDeafened(true)"), "{calls}");

    program.desktop(
        DesktopEvent::Tray(TrayEvent::Open {
            activation_token: None,
        }),
        cx,
    );
    assert_eq!(activations(&program, cx), [false]);

    program.app.update(cx, |app, _| app.exit_ready = false);
    program.desktop(DesktopEvent::Tray(TrayEvent::Quit), cx);
    assert!(program.app.read_with(cx, |app, _| app.is_leaving_to_quit()));
    let calls = program.calls.take();
    assert!(matches!(calls.last(), Some(ClientCommand::Shutdown)));
}

#[gpui::test]
fn a_second_start_brings_the_window_and_opens_its_invite(cx: &mut TestAppContext) {
    let program = Program::on("bookmarks", cx);
    let started = |link: Option<&str>| {
        DesktopEvent::StartedAgain(FocusRequest {
            invite: link.and_then(Invite::from_link),
            activation_token: None,
        })
    };
    program.desktop(started(None), cx);
    assert!(program.read(cx, |model| model.chat.server_dialog.is_none()));

    program.desktop(
        started(Some("pylon://join?host=chat.example&code=ABCD-EFGH")),
        cx,
    );
    assert_eq!(activations(&program, cx), [false, false]);
    let dialog = program.read(cx, |model| model.chat.server_dialog.clone().unwrap());
    assert_eq!(dialog.host, "chat.example");
    assert_eq!(dialog.invite, "ABCDEFGH");
    // Whoever is not signed in still asks a server about itself.
    assert!(matches!(
        &program.chat.take()[..],
        [(NO_SESSION, ChatCommand::ProbeServer { host, .. })] if host == "chat.example"
    ));
}

#[gpui::test]
fn a_second_start_with_an_impossible_code_says_so_and_opens_no_dialog(cx: &mut TestAppContext) {
    let program = Program::on("bookmarks", cx);
    let invite = Invite::from_link("pylon://join?host=chat.example&code=ABCD-EFG0");
    assert!(invite.is_some());
    let request = FocusRequest {
        invite,
        activation_token: None,
    };
    program.desktop(DesktopEvent::StartedAgain(request), cx);
    assert_eq!(activations(&program, cx), [false]);
    program.read(cx, |model| {
        assert!(model.chat.server_dialog.is_none());
        let said: Vec<_> = model.ui.notices.iter().map(|n| n.text.as_str()).collect();
        assert_eq!(said, ["That invite is not valid or has expired."]);
    });
    assert!(program.chat.take().is_empty());
}

// ── The keyring ────────────────────────────────────────────────────────────

fn connect(id: &str) -> Action {
    Action::Servers(ServerAction::Connect(id.into()))
}

fn signed_in_with(program: &Program) -> Vec<String> {
    let commands = program.calls.take();
    let passwords = commands.iter().filter_map(|command| match command {
        ClientCommand::SignIn { password, .. } => Some(password.expose().to_owned()),
        _ => None,
    });
    passwords.collect()
}

#[gpui::test]
fn a_saved_server_is_signed_in_to_with_the_keyrings_password(cx: &mut TestAppContext) {
    let program = Program::on("bookmarks", cx);
    let key = "pylon-client:bookmark:a".to_owned();
    let held = [(key, ("chris".to_owned(), b"from the keyring".to_vec()))];
    program.keys.borrow_mut().held = Some(held.into());

    program.act(connect("a"), cx);
    assert!(
        signed_in_with(&program).is_empty(),
        "the answer is not here"
    );
    program.keyring_answers(cx);
    assert_eq!(signed_in_with(&program), ["from the keyring"]);
}

#[gpui::test]
fn without_a_password_in_the_keyring_the_user_is_asked(cx: &mut TestAppContext) {
    for held in [Some(HashMap::new()), None] {
        let program = Program::on("bookmarks", cx);
        program.keys.borrow_mut().held = held;
        program.act(connect("a"), cx);
        program.keyring_answers(cx);
        assert!(signed_in_with(&program).is_empty());
        let asked = program.read(cx, |model| model.chat.ask_password.clone());
        assert_eq!(asked.as_deref(), Some("a"));
    }
}

#[gpui::test]
fn without_a_keyring_a_password_is_kept_for_the_run(cx: &mut TestAppContext) {
    let program = Program::on("bookmarks", cx);
    let account = |state| vec![Wake::Core(ClientEvent::Account(state))];
    program.act(connect("a"), cx);
    program.keyring_answers(cx);
    program.act(
        Action::Servers(ServerAction::PasswordTyped {
            bookmark: "a".into(),
            password: Secret::new("typed once".into()),
        }),
        cx,
    );
    assert_eq!(signed_in_with(&program), ["typed once"]);
    // It let us in, so it is to be kept.
    let online = AccountState::Online {
        me: 1.into(),
        server: "pylon.example:8443".into(),
        link: pylon_call_api::EventLink::Connected,
    };
    program.wake(account(online), cx);
    program.keyring_answers(cx);
    program.wake(account(AccountState::SignedOut(None)), cx);
    program.done.take();

    program.act(connect("a"), cx);
    assert_eq!(signed_in_with(&program), ["typed once"], "nobody is asked");
    assert!(
        program
            .done
            .take()
            .iter()
            .all(|line| !line.contains("read"))
    );

    let written = format!("{:?}", program.requests(cx));
    assert!(written.contains("save_password"));
    assert!(!written.contains("typed once"));
}

#[gpui::test]
fn a_password_is_deleted_only_after_its_write_is_over(cx: &mut TestAppContext) {
    let program = Program::on("bookmarks", cx);
    program.keys.borrow_mut().held = Some(HashMap::new());
    let bookmark = program.read(cx, |model| model.chat.bookmarks.get("a").cloned().unwrap());
    program.app.update(cx, |app, cx| {
        app.save_password(&bookmark, &Secret::new("short lived".into()), cx);
    });
    program.act(Action::Servers(ServerAction::Delete("a".into())), cx);
    let write = "write pylon-client:bookmark:a";
    let delete = "delete pylon-client:bookmark:a";
    assert_eq!(program.done.take(), [format!("{write} asked")]);
    program.keyring_answers(cx);
    program.keyring_answers(cx);
    assert_eq!(
        program.done.take(),
        [
            format!("{write} done"),
            format!("{delete} asked"),
            format!("{delete} done")
        ]
    );
    assert_eq!(program.keys.borrow().held.as_ref().unwrap().len(), 0);
}

#[gpui::test]
fn a_refused_password_is_asked_for_again(cx: &mut TestAppContext) {
    let program = Program::on("bookmarks", cx);
    let key = "pylon-client:bookmark:a".to_owned();
    let held = [(key, ("chris".to_owned(), b"an old one".to_vec()))];
    program.keys.borrow_mut().held = Some(held.into());
    program.act(connect("a"), cx);
    program.keyring_answers(cx);
    program.wake(
        vec![Wake::Core(ClientEvent::Account(AccountState::SignedOut(
            Some(SignInError::WrongPassword),
        )))],
        cx,
    );
    let asked = program.read(cx, |model| model.chat.ask_password.clone());
    assert_eq!(asked.as_deref(), Some("a"));
}

// ── Pictures ───────────────────────────────────────────────────────────────

/// A view that draws one picture of a message, as the feed will.
struct Drawn {
    app: Entity<ClientApp>,
    file: Attachment,
    shown_in: Size<DevicePixels>,
    renders: usize,
    last: Option<PictureState>,
    /// Renders that had no copy after one that had.
    gaps: usize,
}

impl Render for Drawn {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let (file, shown_in, view) = (self.file.clone(), self.shown_in, cx.entity_id());
        let had = matches!(self.last, Some(PictureState::Ready(_)));
        self.last = Some(self.app.update(cx, |app, cx| {
            app.picture(view, &GENERAL.into(), &file, shown_in, cx)
        }));
        self.gaps += usize::from(had && !matches!(self.last, Some(PictureState::Ready(_))));
        div()
    }
}

/// The window's root: starts each frame and draws two pictures.
struct Wall {
    app: Entity<ClientApp>,
    drawn: Vec<Entity<Drawn>>,
}

impl Render for Wall {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app.update(cx, |app, cx| app.begin_frame(window, cx));
        gpui::ParentElement::children(div(), self.drawn.clone())
    }
}

fn png(width: u32, height: u32) -> Arc<[u8]> {
    let pixels = vec![200; width as usize * height as usize * 4];
    let frame = gpui::ImageFrame::from_bgra(width, height, pixels, Duration::ZERO).unwrap();
    pylon_ui::encode_png(&RenderImage::from_frames([frame]))
        .unwrap()
        .into()
}

fn attached(n: u64) -> Attachment {
    Attachment {
        id: (7000 + n).into(),
        filename: format!("{n}.png"),
        content_type: "image/png".into(),
        size: 1000,
        url: format!("/files/attachments/{n}.png"),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::Image,
    }
}

fn boxed(side: i32) -> Size<DevicePixels> {
    size(DevicePixels(side), DevicePixels(side))
}

/// A program whose window draws the pictures `1..=count`, each from a message of its own.
fn wall(count: u64, cx: &mut TestAppContext) -> (Program, Vec<Entity<Drawn>>) {
    let program = Program::on("channels", cx);
    program.act(Action::Tabs(TabAction::OpenChat(GENERAL.into())), cx);
    let opened = program.chat.take();
    let Some(req_id) = opened.iter().find_map(|(_, command)| match command {
        ChatCommand::LoadLatest { req_id, .. } => Some(*req_id),
        _ => None,
    }) else {
        panic!("the page was not asked for: {opened:?}");
    };
    let page = (1..=count)
        .rev()
        .map(|n| Message {
            attachments: vec![attached(n)],
            ..message(GENERAL, 8000 + n, "")
        })
        .collect();
    program.hear(
        ChatEvent::LatestPage {
            req_id,
            channel: GENERAL.into(),
            result: Ok((page, true)),
        },
        cx,
    );
    let app = program.app.clone();
    let mut drawn = Vec::new();
    let wall = cx.add_window(|_, cx| {
        drawn = (1..=count)
            .map(|n| {
                cx.new(|_| Drawn {
                    app: app.clone(),
                    file: attached(n),
                    shown_in: boxed(40),
                    renders: 0,
                    last: None,
                    gaps: 0,
                })
            })
            .collect();
        Wall {
            app: app.clone(),
            drawn: drawn.clone(),
        }
    });
    program
        .app
        .update(cx, |app, _| app.desk.window = Some(wall.into()));
    cx.run_until_parked();
    (program, drawn)
}

fn fetched(program: &Program) -> Vec<String> {
    let commands = program.chat.take();
    let urls = commands
        .into_iter()
        .filter_map(|(_, command)| match command {
            ChatCommand::FetchAttachmentBytes { url, .. } => Some(url),
            _ => None,
        });
    urls.collect()
}

fn bytes_come(program: &Program, n: u64, bytes: Arc<[u8]>, cx: &mut TestAppContext) {
    let url = attached(n).url;
    program.hear(
        ChatEvent::AttachmentBytes {
            url,
            result: Ok(bytes),
        },
        cx,
    );
}

fn renders(drawn: &Entity<Drawn>, cx: &TestAppContext) -> usize {
    drawn.read_with(cx, |drawn, _| drawn.renders)
}

fn is_ready(drawn: &Entity<Drawn>, cx: &TestAppContext) -> bool {
    drawn.read_with(cx, |drawn, _| {
        matches!(drawn.last, Some(PictureState::Ready(_)))
    })
}

#[gpui::test]
fn a_picture_is_fetched_once_decoded_apart_and_told_to_the_one_who_asked(cx: &mut TestAppContext) {
    let (program, drawn) = wall(2, cx);
    let urls = [attached(1).url, attached(2).url];
    assert_eq!(fetched(&program), urls);
    let before = [renders(&drawn[0], cx), renders(&drawn[1], cx)];

    bytes_come(&program, 1, png(80, 60), cx);

    assert!(is_ready(&drawn[0], cx));
    assert!(!is_ready(&drawn[1], cx));
    assert_eq!(renders(&drawn[0], cx), before[0] + 1, "told once");
    let Some(PictureState::Ready(shown)) = drawn[0].read_with(cx, |d, _| d.last.clone()) else {
        unreachable!()
    };
    assert_eq!((shown.width, shown.height), (80, 60));

    // Drawn again it comes from the cache.
    drawn[0].update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(is_ready(&drawn[0], cx));
    assert!(fetched(&program).is_empty());
    let held = program.app.read_with(cx, |app, _| app.pictures_held());
    assert_eq!(held, 1);
}

#[gpui::test]
fn a_picture_that_cannot_be_had_says_why_and_is_not_asked_for_again(cx: &mut TestAppContext) {
    let (program, drawn) = wall(2, cx);
    fetched(&program);
    let refused = RequestError::NoAnswer("the server is away".into());
    program.hear(
        ChatEvent::AttachmentBytes {
            url: attached(1).url,
            result: Err(refused),
        },
        cx,
    );
    bytes_come(&program, 2, b"no picture at all".to_vec().into(), cx);
    for (drawn, said) in [(&drawn[0], "the server is away"), (&drawn[1], "")] {
        drawn.read_with(cx, |drawn, _| match &drawn.last {
            Some(PictureState::Failed(reason)) => assert!(reason.contains(said), "{reason}"),
            other => panic!("{other:?}"),
        });
        drawn.update(cx, |_, cx| cx.notify());
    }
    cx.run_until_parked();
    assert!(fetched(&program).is_empty());

    // Until the user says so.
    program.app.update(cx, |app, cx| {
        app.retry_picture(&GENERAL.into(), &attached(2), cx);
    });
    assert_eq!(fetched(&program), [attached(2).url]);
    bytes_come(&program, 2, png(8, 8), cx);
    drawn[1].update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(is_ready(&drawn[1], cx));
}

#[gpui::test]
fn a_picture_whose_decoder_panics_has_failed_and_the_window_goes_on(cx: &mut TestAppContext) {
    // More than are decoded at a time: each that panics makes room for the next.
    let count = 6;
    let (program, drawn) = wall(count, cx);
    fetched(&program);
    for n in 1..count {
        bytes_come(&program, n, pictures::PANICS.into(), cx);
    }
    bytes_come(&program, count, png(80, 60), cx);
    for drawn in &drawn[..5] {
        drawn.read_with(cx, |drawn, _| {
            let last = &drawn.last;
            assert!(matches!(last, Some(PictureState::Failed(_))), "{last:?}");
        });
    }
    assert!(is_ready(&drawn[5], cx));
}

#[gpui::test]
fn a_deleted_messages_picture_leaves_the_cache_and_a_sessions_end_empties_it(
    cx: &mut TestAppContext,
) {
    let (program, _drawn) = wall(3, cx);
    for n in 1..=3 {
        bytes_come(&program, n, png(20, 20), cx);
    }
    let held = |cx: &TestAppContext| program.app.read_with(cx, |app, _| app.pictures_held());
    assert_eq!(held(cx), 3);
    // Nobody draws them from here on.
    let elsewhere = cx.add_window(|_, _| Blank);
    program
        .app
        .update(cx, |app, _| app.desk.window = Some(elsewhere.into()));
    program.hear(
        ChatEvent::MessageDeleted {
            channel: GENERAL.into(),
            message_id: 8002.into(),
            last_message_id: Some(8003.into()),
        },
        cx,
    );
    assert_eq!(held(cx), 2);
    let kept = program.app.read_with(cx, |app, _| {
        [1, 2, 3].map(|n| {
            app.picture_size(&PictureKey::Boxed(attached(n).url))
                .is_some()
        })
    });
    assert_eq!(kept, [true, false, true]);

    program.hear(ChatEvent::SessionClosed, cx);
    assert_eq!(held(cx), 0);
}

#[gpui::test]
fn pictures_that_are_off_screen_go_when_the_budget_is_reached(cx: &mut TestAppContext) {
    // Two of these fit, a third does not.
    let one = 40 * 40 * 4;
    let (program, drawn) = wall(4, cx);
    program.app.update(cx, |app, _| {
        app.pictures.cache = pylon_ui::ImageCache::new(one * 2 + one / 2);
    });
    let wall = program
        .app
        .read_with(cx, |app, _| app.desk.window.unwrap())
        .downcast::<Wall>()
        .unwrap();
    // One picture on screen at a time.
    for (n, picture) in (1..=4).zip(&drawn) {
        wall.update(cx, |wall, _, cx| {
            wall.drawn = vec![picture.clone()];
            cx.notify();
        })
        .unwrap();
        cx.run_until_parked();
        bytes_come(&program, n, png(40, 40), cx);
        for _ in 0..2 {
            wall.update(cx, |_, _, cx| cx.notify()).unwrap();
            cx.run_until_parked();
        }
        assert!(is_ready(picture, cx), "picture {n} is on screen");
        let held = program
            .app
            .read_with(cx, |app, _| app.pictures.cache.stats().held_bytes);
        assert!(held <= one * 2 + one / 2, "{held} bytes after picture {n}");
    }
}

#[gpui::test]
fn a_larger_box_gets_a_sharper_picture_while_the_old_one_stays(cx: &mut TestAppContext) {
    let (program, drawn) = wall(1, cx);
    bytes_come(&program, 1, png(400, 400), cx);
    let width = |cx: &TestAppContext| {
        drawn[0].read_with(cx, |drawn, _| match &drawn.last {
            Some(PictureState::Ready(shown)) => shown.image.size(0).width.0,
            other => panic!("{other:?}"),
        })
    };
    let small = width(cx);
    assert!((40..=80).contains(&small));
    drawn[0].update(cx, |drawn, cx| {
        drawn.shown_in = boxed(300);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(width(cx) >= 300);
}

fn room(width: i32, height: i32) -> Size<DevicePixels> {
    size(DevicePixels(width), DevicePixels(height))
}

fn drawn_image(drawn: &Entity<Drawn>, cx: &TestAppContext) -> Arc<RenderImage> {
    drawn.read_with(cx, |drawn, _| match &drawn.last {
        Some(PictureState::Ready(shown)) => Arc::clone(&shown.image),
        other => panic!("{other:?}"),
    })
}

fn drawn_width(drawn: &Entity<Drawn>, cx: &TestAppContext) -> i32 {
    drawn_image(drawn, cx).size(0).width.0
}

fn draw_in(drawn: &Entity<Drawn>, shown_in: Size<DevicePixels>, cx: &mut TestAppContext) {
    drawn.update(cx, |drawn, cx| {
        drawn.shown_in = shown_in;
        cx.notify();
    });
    cx.run_until_parked();
}

/// The window moves to a screen of another scale, its views asking for these boxes from then on.
fn move_to_scale(
    program: &Program,
    views: [(&Entity<Drawn>, Size<DevicePixels>); 2],
    scale: f32,
    cx: &mut TestAppContext,
) {
    for (drawn, shown_in) in views {
        drawn.update(cx, |drawn, _| drawn.shown_in = shown_in);
    }
    let window = program.app.read_with(cx, |app, _| app.desk.window.unwrap());
    cx.simulate_window_scale_factor_change(window, scale);
    cx.run_until_parked();
}

fn decodes(program: &Program, cx: &TestAppContext) -> usize {
    program.app.read_with(cx, |app, _| app.pictures.decodes)
}

/// A thumbnail as the Files tab asks for it, after what that sets going is done.
fn thumbnail(program: &Program, n: u64, side: i32, cx: &mut TestAppContext) -> PictureState {
    let view = program.app.entity_id();
    let ask = |cx: &mut TestAppContext| {
        let state = program.app.update(cx, |app, cx| {
            app.thumbnail(view, &GENERAL.into(), &attached(n), boxed(side), cx)
        });
        cx.run_until_parked();
        state
    };
    ask(cx);
    ask(cx)
}

fn thumbnail_image(
    program: &Program,
    n: u64,
    side: i32,
    cx: &mut TestAppContext,
) -> Arc<RenderImage> {
    match thumbnail(program, n, side, cx) {
        PictureState::Ready(shown) => shown.image,
        other => panic!("{other:?}"),
    }
}

#[gpui::test]
fn a_scale_change_decodes_a_held_picture_once_down_as_well_as_up(cx: &mut TestAppContext) {
    let (program, drawn) = wall(2, cx);
    // Two views of the first picture: the box of a feed's picture, and a small one.
    let [feed, small] = [&drawn[0], &drawn[1]];
    small.update(cx, |drawn, cx| {
        drawn.file = attached(1);
        cx.notify();
    });
    draw_in(feed, room(756, 516), cx);
    bytes_come(&program, 1, png(1200, 1200), cx);
    // The test window's scale is 2.
    assert_eq!(drawn_width(feed, cx), 1032);

    for (scale, box_of_feed, side, copy) in [
        (1.5, room(568, 388), 60, 776),
        (1.0, room(378, 258), 40, 516),
        (2.0, room(756, 516), 80, 1032),
    ] {
        let before = decodes(&program, cx);
        move_to_scale(
            &program,
            [(feed, box_of_feed), (small, boxed(side))],
            scale,
            cx,
        );
        assert_eq!(decodes(&program, cx), before + 1, "at {scale}");
        assert_eq!(drawn_width(feed, cx), copy, "at {scale}");
        assert_eq!(drawn_width(small, cx), copy, "at {scale}");
    }
    assert_eq!(
        feed.read_with(cx, |drawn, _| drawn.gaps),
        0,
        "a copy was always drawn"
    );
}

#[gpui::test]
fn a_picture_drawn_at_an_unchanged_size_is_decoded_once(cx: &mut TestAppContext) {
    let (program, drawn) = wall(1, cx);
    draw_in(&drawn[0], room(568, 388), cx);
    bytes_come(&program, 1, png(1200, 1200), cx);
    let first = drawn_image(&drawn[0], cx);
    for _ in 0..3 {
        draw_in(&drawn[0], room(568, 388), cx);
    }
    assert_eq!(decodes(&program, cx), 1);
    assert!(Arc::ptr_eq(&first, &drawn_image(&drawn[0], cx)));
}

#[gpui::test]
fn two_views_of_one_picture_at_different_sizes_do_not_have_it_decoded_in_turns(
    cx: &mut TestAppContext,
) {
    let (program, drawn) = wall(2, cx);
    // Both of the first picture; the smaller asks last.
    draw_in(&drawn[0], room(378, 258), cx);
    drawn[1].update(cx, |drawn, cx| {
        drawn.file = attached(1);
        cx.notify();
    });
    cx.run_until_parked();
    bytes_come(&program, 1, png(1200, 1200), cx);
    let settled = decodes(&program, cx);
    assert!(settled <= 2, "{settled} decodes");
    let held = drawn_image(&drawn[0], cx);
    for _ in 0..3 {
        draw_in(&drawn[0], room(378, 258), cx);
        draw_in(&drawn[1], room(40, 40), cx);
    }
    assert_eq!(decodes(&program, cx), settled);
    // The larger of the two counts, for both.
    assert_eq!(held.size(0).width.0, 516);
    assert!(Arc::ptr_eq(&held, &drawn_image(&drawn[0], cx)));
    assert!(Arc::ptr_eq(&held, &drawn_image(&drawn[1], cx)));
}

#[gpui::test]
fn a_smaller_view_alone_after_a_larger_one_has_nothing_decoded(cx: &mut TestAppContext) {
    let (program, drawn) = wall(1, cx);
    draw_in(&drawn[0], room(378, 258), cx);
    bytes_come(&program, 1, png(1200, 1200), cx);
    let held = drawn_image(&drawn[0], cx);
    assert_eq!(held.size(0).width.0, 516);
    let settled = decodes(&program, cx);
    for _ in 0..2 {
        draw_in(&drawn[0], room(40, 40), cx);
        assert!(Arc::ptr_eq(&held, &drawn_image(&drawn[0], cx)));
        draw_in(&drawn[0], room(378, 258), cx);
    }
    assert_eq!(decodes(&program, cx), settled);
}

#[gpui::test]
fn a_window_made_smaller_has_nothing_decoded(cx: &mut TestAppContext) {
    let (program, _drawn) = wall(1, cx);
    bytes_come(&program, 1, png(2000, 1500), cx);
    let url = attached(1).url;
    let view = program.app.entity_id();
    let copy = |side: i32, cx: &mut TestAppContext| {
        let ask = |cx: &mut TestAppContext| {
            let state = program.app.update(cx, |app, cx| {
                app.fitted_picture(view, &url, boxed(side), cx)
            });
            cx.run_until_parked();
            state
        };
        ask(cx);
        match ask(cx) {
            PictureState::Ready(shown) => shown.image,
            other => panic!("{other:?}"),
        }
    };
    let large = copy(800, cx);
    let settled = decodes(&program, cx);
    for side in [700, 400, 120] {
        assert!(Arc::ptr_eq(&large, &copy(side, cx)), "{side}");
    }
    assert_eq!(decodes(&program, cx), settled);
    // Larger than it has been: decoded for that.
    assert!(copy(1200, cx).size(0).width.0 >= 1200);
    assert_eq!(decodes(&program, cx), settled + 1);
}

#[gpui::test]
fn a_picture_the_cache_let_go_of_is_decoded_for_the_view_that_asks_then(cx: &mut TestAppContext) {
    let (program, drawn) = wall(1, cx);
    draw_in(&drawn[0], room(378, 258), cx);
    bytes_come(&program, 1, png(1200, 1200), cx);
    assert_eq!(drawn_width(&drawn[0], cx), 516);
    program.app.update(cx, |app, _| {
        app.pictures.cache = pylon_ui::ImageCache::default();
    });
    draw_in(&drawn[0], room(40, 40), cx);
    assert_eq!(drawn_width(&drawn[0], cx), 80);
}

#[gpui::test]
fn a_files_thumbnail_and_the_feeds_picture_are_held_apart(cx: &mut TestAppContext) {
    let (program, drawn) = wall(1, cx);
    draw_in(&drawn[0], room(756, 516), cx);
    bytes_come(&program, 1, png(1200, 1200), cx);
    let feeds = drawn_image(&drawn[0], cx);
    let thumbs = thumbnail_image(&program, 1, 88, cx);
    assert_eq!((feeds.size(0).width.0, thumbs.size(0).width.0), (1032, 176));
    assert_eq!(decodes(&program, cx), 2);
    for _ in 0..2 {
        draw_in(&drawn[0], room(756, 516), cx);
        assert!(Arc::ptr_eq(&feeds, &drawn_image(&drawn[0], cx)));
        assert!(Arc::ptr_eq(&thumbs, &thumbnail_image(&program, 1, 88, cx)));
    }
    assert_eq!(decodes(&program, cx), 2);
    program.hear(
        ChatEvent::MessageDeleted {
            channel: GENERAL.into(),
            message_id: 8001.into(),
            last_message_id: None,
        },
        cx,
    );
    let held = program.app.read_with(cx, |app, _| app.pictures_held());
    assert_eq!(held, 0, "both go with the message");
}

#[gpui::test]
fn a_thumbnail_is_decoded_to_fill_its_square(cx: &mut TestAppContext) {
    let (program, _drawn) = wall(3, cx);
    // Wide, tall, and one narrower than the square, which keeps its own size.
    for (n, (width, height), copy) in [
        (1, (1200, 600), (352, 176)),
        (2, (600, 1200), (176, 352)),
        (3, (40, 200), (40, 200)),
    ] {
        thumbnail(&program, n, 88, cx);
        bytes_come(&program, n, png(width, height), cx);
        let size = thumbnail_image(&program, n, 88, cx).size(0);
        assert_eq!((size.width.0, size.height.0), copy, "{width} x {height}");
    }
}

#[gpui::test]
fn a_held_picture_that_cannot_be_read_again_is_tried_once_for_a_box(cx: &mut TestAppContext) {
    let (program, drawn) = wall(1, cx);
    bytes_come(&program, 1, png(1200, 1200), cx);
    let held = drawn_image(&drawn[0], cx);
    // What is fetched for it now is no picture.
    let url = attached(1).url;
    program.act(Action::Files(FileAction::ForgetImage { url }), cx);
    draw_in(&drawn[0], room(568, 388), cx);
    program.act(
        Action::Files(FileAction::FetchImage {
            channel: GENERAL.into(),
            file: attached(1),
        }),
        cx,
    );
    bytes_come(&program, 1, Arc::from(&b"no picture"[..]), cx);
    for _ in 0..3 {
        draw_in(&drawn[0], room(568, 388), cx);
    }
    assert_eq!(decodes(&program, cx), 2);
    assert!(Arc::ptr_eq(&held, &drawn_image(&drawn[0], cx)));
}

#[gpui::test]
fn a_file_too_large_for_the_feed_is_not_fetched(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    let file = Attachment {
        size: pylon_client_state::files::INLINE_IMAGE_MAX_BYTES + 1,
        ..attached(1)
    };
    let view = program.app.entity_id();
    let state = program.app.update(cx, |app, cx| {
        app.picture(view, &GENERAL.into(), &file, boxed(40), cx)
    });
    cx.run_until_parked();
    assert!(matches!(state, PictureState::TooLarge));
    assert!(fetched(&program).is_empty());
}

#[gpui::test]
fn the_viewers_picture_is_whole_and_survives_its_message(cx: &mut TestAppContext) {
    let (program, _drawn) = wall(1, cx);
    bytes_come(&program, 1, png(400, 300), cx);
    program.act(
        Action::Files(FileAction::OpenImage {
            channel: GENERAL.into(),
            message: 8001.into(),
            file: 7001.into(),
        }),
        cx,
    );
    assert!(program.read(cx, |m| matches!(m.chat.viewer, Some(Viewer::Image(_)))));
    let url = attached(1).url;
    let view = program.app.entity_id();
    let whole = |cx: &mut TestAppContext| {
        let state = program
            .app
            .update(cx, |app, cx| app.whole_picture(view, &url, cx));
        cx.run_until_parked();
        state
    };
    assert!(matches!(whole(cx), PictureState::Loading));
    let PictureState::Ready(shown) = whole(cx) else {
        panic!("it was decoded meanwhile");
    };
    assert_eq!(shown.image.size(0).width.0, 400);
    program.hear(
        ChatEvent::MessageDeleted {
            channel: GENERAL.into(),
            message_id: 8001.into(),
            last_message_id: None,
        },
        cx,
    );
    assert!(matches!(whole(cx), PictureState::Ready(_)));
}

#[gpui::test]
fn a_waiting_files_picture_goes_when_the_file_does(cx: &mut TestAppContext) {
    let program = Program::on("chat", cx);
    let general = ChannelId::from(GENERAL);
    let file = program.read(cx, |m| m.chat.pending_files(&general)[0].id);
    let view = program.app.entity_id();
    let ask = |cx: &mut TestAppContext| {
        let state = program.app.update(cx, |app, cx| {
            app.waiting_picture(view, &general, file, boxed(64), cx)
        });
        cx.run_until_parked();
        state
    };
    assert!(matches!(ask(cx), PictureState::Loading));
    assert!(matches!(ask(cx), PictureState::Ready(_)));
    program.act(
        Action::Chat(ChatAction::RemoveFile {
            channel: general.clone(),
            file,
        }),
        cx,
    );
    let held = program.app.read_with(cx, |app, _| app.pictures_held());
    assert_eq!(held, 0);
    assert!(matches!(ask(cx), PictureState::Failed(_)));
}

#[gpui::test]
fn the_viewers_smaller_copy_leaves_the_feeds_alone(cx: &mut TestAppContext) {
    let (program, drawn) = wall(1, cx);
    bytes_come(&program, 1, png(2000, 1500), cx);
    let url = attached(1).url;
    let view = program.app.entity_id();
    let copy = |side: i32, cx: &mut TestAppContext| {
        let ask = |cx: &mut TestAppContext| {
            let state = program.app.update(cx, |app, cx| {
                app.fitted_picture(view, &url, boxed(side), cx)
            });
            cx.run_until_parked();
            state
        };
        ask(cx);
        match ask(cx) {
            PictureState::Ready(shown) => {
                assert_eq!((shown.width, shown.height), (2000, 1500));
                shown.image
            }
            other => panic!("{other:?}"),
        }
    };
    let feeds = |cx: &TestAppContext| {
        drawn[0].read_with(cx, |drawn, _| match &drawn.last {
            Some(PictureState::Ready(shown)) => Arc::clone(&shown.image),
            other => panic!("{other:?}"),
        })
    };
    let before = feeds(cx);
    assert!(before.size(0).width.0 < 200);
    let fitted = copy(400, cx);
    assert!((400..=800).contains(&fitted.size(0).width.0));
    // The window was made larger.
    assert!(copy(1200, cx).size(0).width.0 >= 1200);

    drawn[0].update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(Arc::ptr_eq(&before, &feeds(cx)));
    assert!(fetched(&program).len() <= 1, "the bytes are here already");
}

#[gpui::test]
fn a_picture_has_failed_until_it_is_asked_for_again(cx: &mut TestAppContext) {
    let (program, _drawn) = wall(3, cx);
    let failed = |cx: &TestAppContext| {
        program.app.read_with(cx, |app, _| {
            [1, 2, 3].map(|n| app.picture_failed(&PictureKey::Boxed(attached(n).url)))
        })
    };
    assert_eq!(failed(cx), [false; 3], "they are on their way");
    program.hear(
        ChatEvent::AttachmentBytes {
            url: attached(1).url,
            result: Err(RequestError::NoAnswer("the server is away".into())),
        },
        cx,
    );
    bytes_come(&program, 2, b"no picture at all".to_vec().into(), cx);
    bytes_come(&program, 3, png(8, 8), cx);
    assert_eq!(failed(cx), [true, true, false]);
    for n in [1, 2] {
        program.app.update(cx, |app, cx| {
            app.retry_picture(&GENERAL.into(), &attached(n), cx);
        });
    }
    assert_eq!(failed(cx), [false; 3]);
}

#[gpui::test]
fn a_decoded_profile_picture_is_told_to_the_feed(cx: &mut TestAppContext) {
    let program = Program::on("profile", cx);
    let source = program.read(cx, |m| {
        let source = m.core.avatars.source_for_client(&MIA.into());
        source.unwrap().to_owned()
    });
    let told = Rc::new(RefCell::new(Changed::EMPTY));
    let sum = Rc::clone(&told);
    let _subscription = cx.update(|cx| {
        cx.subscribe(&program.app, move |_, changed: &ModelChanged, _| {
            sum.borrow_mut().insert(changed.0);
        })
    });
    program.app.update(cx, |app, cx| {
        app.schedule_avatar_decode(source, png(64, 64), cx);
    });
    cx.run_until_parked();
    assert!(told.borrow().contains(Changed::CHAT_FEED));
    let shown = program
        .app
        .read_with(cx, |app, _| app.avatar_for_client(&MIA.into()));
    assert!(shown.is_some());
}

// ── Waiting files' texts ───────────────────────────────────────────────────

/// A view that shows the text of the file `0` in General's composer.
struct Reader {
    app: Entity<ClientApp>,
    file: u64,
    last: Vec<TextState>,
}

impl Render for Reader {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (view, file) = (cx.entity_id(), self.file);
        let state = self.app.update(cx, |app, cx| {
            app.waiting_text(view, &GENERAL.into(), file, cx)
        });
        self.last.push(state);
        div()
    }
}

#[gpui::test]
fn a_waiting_files_text_is_read_once_told_to_who_asked_and_goes_with_the_file(
    cx: &mut TestAppContext,
) {
    let folder = Folder::new("waiting-text");
    let path = folder.0.join("notes.txt");
    std::fs::write(&path, "one\ntwo\n").unwrap();
    let program = Program::on("channels", cx);
    let general = ChannelId::from(GENERAL);
    let gone = folder.0.join("gone.txt");
    std::fs::write(&gone, "short lived").unwrap();
    program.app.update(cx, |app, cx| {
        app.attach_paths(general.clone(), vec![path.clone(), gone.clone()], cx);
    });
    cx.run_until_parked();
    std::fs::remove_file(&gone).unwrap();
    let files = program.read(cx, |m| {
        let waiting = m.chat.pending_files(&general);
        waiting.iter().map(|file| file.id).collect::<Vec<_>>()
    });
    let show = |file: u64, cx: &mut TestAppContext| {
        let app = program.app.clone();
        let window = cx.add_window(|_, _| Reader {
            app,
            file,
            last: Vec::new(),
        });
        cx.run_until_parked();
        window
    };
    let last = |window: WindowHandle<Reader>, cx: &mut TestAppContext| {
        window
            .update(cx, |reader, _, _| std::mem::take(&mut reader.last))
            .unwrap()
    };
    let first = show(files[0], cx);
    let states = last(first, cx);
    let [TextState::Loading, .., TextState::Ready(text)] = &states[..] else {
        panic!("{states:?}");
    };
    assert_eq!((&*text.text, text.cut), ("one\ntwo\n", false));

    // It is not read again.
    std::fs::write(&path, "something else").unwrap();
    let again = show(files[0], cx);
    let states = last(again, cx);
    assert!(matches!(&states[..], [TextState::Ready(held)] if held == text));

    let unreadable = show(files[1], cx);
    let states = last(unreadable, cx);
    assert!(matches!(states.last(), Some(TextState::Failed(_))));

    for file in files {
        let channel = general.clone();
        program.act(Action::Chat(ChatAction::RemoveFile { channel, file }), cx);
    }
    assert_eq!(program.app.read_with(cx, |app, _| app.texts_held()), 0);
    first.update(cx, |_, _, cx| cx.notify()).unwrap();
    cx.run_until_parked();
    let states = last(first, cx);
    assert!(matches!(&states[..], [TextState::Failed(_)]));
}

// ── Opened with the system ─────────────────────────────────────────────────

fn film(n: u64, filename: &str, content_type: &str) -> Attachment {
    Attachment {
        filename: filename.into(),
        content_type: content_type.into(),
        kind: AttachmentKind::Video,
        ..attached(n)
    }
}

/// A program that keeps what it opens in `folder`.
fn opens_in(folder: &Path, cx: &mut TestAppContext) -> Program {
    let program = Program::on("channels", cx);
    program.app.update(cx, |app, _| {
        app.openings = Openings::in_folder(folder.into())
    });
    program.done.take();
    program
}

/// Asks for a file to be opened. The downloads that were asked of the server for it, with where to.
fn open_film(program: &Program, file: &Attachment, cx: &mut TestAppContext) -> Vec<(u64, PathBuf)> {
    program.app.update(cx, |app, cx| {
        app.open_with_system(GENERAL.into(), file, cx);
    });
    cx.run_until_parked();
    let commands = program.chat.take().into_iter();
    let downloads = commands.filter_map(|(_, command)| match command {
        ChatCommand::DownloadFile { req_id, dest, .. } => Some((req_id, dest)),
        _ => None,
    });
    downloads.collect()
}

fn finished(req_id: u64, result: Result<PathBuf, RequestError>) -> ChatEvent {
    ChatEvent::DownloadFinished {
        req_id,
        filename: "a film".into(),
        result,
    }
}

fn opened(program: &Program) -> Vec<String> {
    let done = program.done.take().into_iter();
    done.filter(|line| line.starts_with("open ")).collect()
}

#[gpui::test]
fn a_film_is_fetched_once_and_opened_each_time_it_is_asked_for(cx: &mut TestAppContext) {
    let folder = Folder::new("film");
    let kept = folder.0.join("opened");
    let program = opens_in(&kept, cx);
    let film = film(1, "demo.exe", "video/mp4");
    let asked = open_film(&program, &film, cx);
    let [(req_id, path)] = &asked[..] else {
        panic!("{asked:?}");
    };
    assert!(path.starts_with(&kept), "{}", path.display());
    assert!(path.ends_with("pylon demo.mp4"), "{}", path.display());
    assert!(open_film(&program, &film, cx).is_empty(), "it is coming");
    assert!(opened(&program).is_empty(), "it is not whole yet");

    std::fs::write(path, "film").unwrap();
    program.hear(finished(*req_id, Ok(path.clone())), cx);
    let line = format!("open {}", path.display());
    assert_eq!(opened(&program), std::slice::from_ref(&line));
    assert!(open_film(&program, &film, cx).is_empty());
    assert_eq!(opened(&program), [line]);
    let requests = program.requests(cx);
    let last = requests.last().unwrap();
    assert_eq!(last["request"], "open_file");
    assert_eq!(last["name"], "pylon demo.mp4");
}

#[gpui::test]
fn a_film_that_did_not_arrive_is_not_opened_and_can_be_asked_for_again(cx: &mut TestAppContext) {
    let folder = Folder::new("no-film");
    let program = opens_in(&folder.0.join("opened"), cx);
    let film = film(1, "demo.mp4", "video/mp4");
    let asked = open_film(&program, &film, cx);
    let refused = RequestError::NoAnswer("the server is away".into());
    program.hear(finished(asked[0].0, Err(refused)), cx);
    assert!(opened(&program).is_empty());
    assert_eq!(open_film(&program, &film, cx).len(), 1);

    // Nor does one that was on its way when the session ended keep its place.
    program.hear(ChatEvent::SessionClosed, cx);
    let coming = program.app.read_with(cx, |app, _| app.openings.coming());
    assert!(coming.is_empty(), "{coming:?}");
}

#[gpui::test]
async fn a_type_without_a_known_extension_is_offered_to_be_saved(cx: &mut TestAppContext) {
    let folder = Folder::new("unheard-of");
    let kept = folder.0.join("opened");
    let program = opens_in(&kept, cx);
    let strange = film(1, "song.bat", "audio/x-unheard-of");
    assert!(open_film(&program, &strange, cx).is_empty());
    cx.simulate_new_path_selection(|_| Some("/tmp/chosen".into()));
    cx.run_until_parked();
    assert!(matches!(
        &program.chat.take()[..],
        [(EPOCH, ChatCommand::DownloadFile { dest, .. })] if dest == Path::new("/tmp/chosen")
    ));
    assert!(opened(&program).is_empty());
    assert!(!kept.exists());
}

#[gpui::test]
fn what_was_opened_is_gone_after_a_quit_and_after_a_start(cx: &mut TestAppContext) {
    let folder = Folder::new("emptied");
    let kept = folder.0.join("opened");
    std::fs::write(folder.0.join("settings.json"), "{}").unwrap();
    let left_behind = |kept: &Path| {
        std::fs::create_dir_all(kept.join("file-7")).unwrap();
        std::fs::write(kept.join("file-7/pylon demo.mp4"), "film").unwrap();
        std::fs::write(kept.join("stray"), "a file").unwrap();
    };
    // The run before crashed.
    left_behind(&kept);
    let program = opens_in(&kept, cx);
    assert_eq!(folder.names(), ["settings.json"]);

    open_film(&program, &film(1, "demo.mp4", "video/mp4"), cx);
    assert_eq!(folder.names(), ["opened", "settings.json"]);
    left_behind(&kept);
    program.app.update(cx, |app, _| app.on_app_quit());
    assert_eq!(folder.names(), ["settings.json"]);

    // The window is closed, and the program is gone before anybody tells it of a quit.
    left_behind(&kept);
    let Program { app, .. } = program;
    cx.update(|_| drop(app));
    cx.run_until_parked();
    assert_eq!(folder.names(), ["settings.json"]);
}

#[cfg(unix)]
#[gpui::test]
fn what_a_link_in_the_folders_place_leads_to_is_left_alone(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let folder = Folder::new("linked");
    let (kept, elsewhere) = (folder.0.join("opened"), folder.0.join("elsewhere"));
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("mine"), "keep me").unwrap();
    std::os::unix::fs::symlink(&elsewhere, &kept).unwrap();
    opens_in(&kept, cx);
    assert!(elsewhere.join("mine").exists());

    // And nobody else looks into the one that is made.
    std::fs::remove_file(&kept).unwrap();
    let program = opens_in(&kept, cx);
    open_film(&program, &film(1, "demo.mp4", "video/mp4"), cx);
    let mode = std::fs::metadata(&kept).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

// ── In a fixture ───────────────────────────────────────────────────────────

#[gpui::test]
fn a_setting_changed_in_a_fixture_comes_back_changed(cx: &mut TestAppContext) {
    let program = Program::on_its_own_cores("settings-appearance", cx);
    let mut chat = program.read(cx, |m| m.core.settings.chat.clone());
    assert_ne!(chat.clock, pylon_call_api::ClockFormat::H24);
    chat.clock = pylon_call_api::ClockFormat::H24;
    program.act(Action::SetChat(chat.clone()), cx);
    assert_eq!(program.read(cx, |m| m.core.settings.chat.clone()), chat);
}

#[gpui::test]
fn mute_and_deafen_switch_in_a_fixture_and_back(cx: &mut TestAppContext) {
    let program = Program::on_its_own_cores("in-call", cx);
    let call =
        |cx: &TestAppContext| program.read(cx, |m| (m.core.call.muted, m.core.call.deafened));
    assert_eq!(call(cx), (false, false));
    program.act(Action::ToggleMute, cx);
    assert!(call(cx).0);
    program.act(Action::ToggleMute, cx);
    program.act(Action::ToggleDeafen, cx);
    assert!(call(cx).1);
    program.act(Action::ToggleDeafen, cx);
    assert!(!call(cx).1);
}

#[gpui::test]
fn people_have_their_pictures_in_a_fixture(cx: &mut TestAppContext) {
    let program = Program::on_its_own_cores("profile", cx);
    let shown = program.app.read_with(cx, |app, _| {
        [1, MIA].map(|client| app.avatar_for_client(&client.into()).is_some())
    });
    assert_eq!(shown, [true, true]);
}

#[gpui::test]
fn retry_video_opens_a_layer_in_a_real_run_and_none_in_a_fixture(cx: &mut TestAppContext) {
    for real in [false, true] {
        let program = Program::on_its_own_cores("in-call", cx);
        let off = VideoState::Off {
            reason: "it was lost".into(),
        };
        let (tried_tx, tried_rx) = std::sync::mpsc::channel();
        program.app.update(cx, |app, cx| {
            app.host(HostChange::Video(off.clone()), cx);
            app.core_thread = real.then(|| std::thread::spawn(|| {}));
            app.recovery = RecoveryDriver::new(
                move |_| {
                    let _ = tried_tx.send(());
                    Err("there is none in a test".into())
                },
                |_| {},
            );
        });
        program.act(Action::RetryVideo, cx);
        if real {
            let tried = tried_rx.recv_timeout(Duration::from_secs(10));
            assert!(tried.is_ok(), "the layer is opened again");
        } else {
            assert!(!program.app.read_with(cx, |app, _| app.recovery.busy()));
            assert!(tried_rx.try_recv().is_err());
            assert_eq!(program.read(cx, |m| m.host.video.state.clone()), off);
        }
        program
            .app
            .update(cx, |app, _| app.recovery.stop(GPU_OPEN_DEADLINE));
    }
}

#[gpui::test]
fn our_profiles_editors_save_in_a_fixture(cx: &mut TestAppContext) {
    let program = Program::on_its_own_cores("profile-own", cx);
    let ours = |cx: &TestAppContext| {
        program.read(cx, |m| {
            m.profile_view(&1.into(), Instant::now()).expect("our own")
        })
    };
    let before = ours(cx);
    let me = |action| Action::Me(action);
    program.act(me(MeAction::SetAbout("Wrote *this* just now.".into())), cx);
    let after = ours(cx);
    assert_eq!(after.about.as_deref(), Some("Wrote *this* just now."));
    assert_eq!(after.status_message, before.status_message);
    assert_eq!(after.clears_in, before.clears_in);

    let message = MeAction::SaveStatusMessage {
        text: "out for lunch".into(),
        clear_after: ClearAfter::Hour,
    };
    program.act(me(message), cx);
    let after = ours(cx);
    assert_eq!(after.status_message.as_deref(), Some("out for lunch"));
    assert_eq!(after.clears_in.as_deref(), Some("Clears in 1 h"));
    program.act(me(MeAction::ClearStatusMessage), cx);
    assert_eq!(ours(cx).status_message, None);

    program.act(me(MeAction::SetName("christopher".into())), cx);
    program.act(me(MeAction::SetStatus(PresenceKind::DoNotDisturb)), cx);
    let after = ours(cx);
    assert_eq!(after.name, "christopher");
    assert_eq!(after.presence, pylon_call_api::Presence::DoNotDisturb);
    assert_eq!(after.about.as_deref(), Some("Wrote *this* just now."));
    assert!(after.avatar.is_some());
}

// ── Dialogs, clipboard, links ──────────────────────────────────────────────

#[gpui::test]
async fn somebodys_picture_is_saved_as_the_server_gave_it(cx: &mut TestAppContext) {
    let folder = Folder::new("save-avatar");
    let program = Program::on("profile", cx);
    let bytes = program.read(cx, |m| {
        m.core.avatars.bytes_for_client(&MIA.into()).cloned()
    });
    let save = |client: u64, cx: &mut TestAppContext| {
        program
            .app
            .update(cx, |app, cx| app.save_avatar(&client.into(), cx));
    };
    save(MIA, cx);
    let dest = folder.0.join("saved.png");
    let chosen = dest.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&dest).unwrap(), bytes.unwrap().to_vec());
    assert!(program.read(cx, |m| m.ui.notices.is_empty()));

    save(MIA, cx);
    let nowhere = folder.0.join("no such folder/saved.png");
    cx.simulate_new_path_selection(move |_| Some(nowhere));
    cx.run_until_parked();
    // Ana has no picture.
    save(3, cx);
    let said = program.read(cx, |m| {
        let notices = m.ui.notices.iter();
        notices
            .map(|notice| notice.text.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said.iter()
            .all(|text| text.starts_with("Couldn't save the picture: "))
    );
}

#[gpui::test]
async fn the_logs_go_where_the_user_says_and_into_the_data_folder_without_a_desktop(
    cx: &mut TestAppContext,
) {
    let folder = Folder::new("export-logs");
    let logs = folder.0.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("client.log"), "a line\n").unwrap();
    let program = Program::on("channels", cx);
    let export = |cx: &mut TestAppContext| program.app.update(cx, |app, cx| app.export_logs(cx));
    program
        .app
        .update(cx, |app, _| app.data_dir = folder.0.clone());

    let done = export(cx);
    cx.run_until_parked();
    assert!(!cx.did_prompt_for_new_path());
    assert_eq!(done.await, Ok(true));
    let mut beside = std::fs::read_dir(&folder.0).unwrap().flatten();
    assert!(beside.any(|file| {
        let name = file.file_name().to_string_lossy().into_owned();
        name.starts_with("pylon-diagnostics-") && name.ends_with(".log")
    }));

    program.app.update(cx, |app, _| app.desk.log = None);
    let dest = folder.0.join("mine.log");
    for (chosen, answer) in [
        (Some(dest.clone()), Ok(true)),
        (None, Ok(false)),
        (
            Some(logs.join("client.log")),
            Err("Choose a location outside Pylon’s internal log folder.".to_owned()),
        ),
    ] {
        let done = export(cx);
        cx.simulate_new_path_selection(move |_| chosen);
        cx.run_until_parked();
        assert_eq!(done.await, answer);
    }
    assert!(std::fs::read_to_string(dest).unwrap().contains("a line"));
    let log = std::fs::read_to_string(logs.join("client.log")).unwrap();
    assert_eq!(log, "a line\n");
}

#[gpui::test]
async fn picked_files_wait_in_the_composer_and_a_folder_is_refused(cx: &mut TestAppContext) {
    let folder = Folder::new("picked");
    let path = folder.0.join("notes.md");
    std::fs::write(&path, "# Notes").unwrap();
    let program = Program::on("channels", cx);
    let general = ChannelId::from(GENERAL);
    program
        .app
        .update(cx, |app, cx| app.pick_files(general.clone(), cx));
    let picked = vec![path.clone(), folder.0.clone()];
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.multiple && !options.directories);
        Some(picked)
    });
    cx.run_until_parked();
    let waiting = program.read(cx, |m| m.chat.pending_files(&general).to_vec());
    let [file] = &waiting[..] else {
        panic!("{waiting:?}");
    };
    assert_eq!((file.name.as_str(), file.size), ("notes.md", 7));
    assert_eq!(file.source, UploadSource::Path(path));
    let notices = program.read(cx, |m| m.ui.notices.clone());
    assert!(notices[0].text.starts_with("Couldn't attach file: "));
}

#[gpui::test]
async fn a_file_is_saved_where_the_user_says(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    let save = |cx: &mut TestAppContext| {
        program.app.update(cx, |app, cx| {
            app.save_file(GENERAL.into(), "/files/x".into(), "x.zip".into(), cx);
        });
    };
    save(cx);
    cx.simulate_new_path_selection(|_| Some("/tmp/elsewhere.zip".into()));
    cx.run_until_parked();
    assert!(matches!(
        &program.chat.take()[..],
        [(EPOCH, ChatCommand::DownloadFile { url, dest, .. })]
            if url == "/files/x" && dest == Path::new("/tmp/elsewhere.zip")
    ));
    save(cx);
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert!(program.chat.take().is_empty(), "the dialog was cancelled");
}

#[gpui::test]
async fn a_picked_picture_becomes_the_profile_picture(cx: &mut TestAppContext) {
    let folder = Folder::new("avatar");
    let path = folder.0.join("me.png");
    std::fs::write(&path, png(300, 300)).unwrap();
    let program = Program::on("channels", cx);
    program.app.update(cx, |app, cx| app.pick_avatar(cx));
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.run_until_parked();
    let sent = program.chat.take();
    let [
        (
            EPOCH,
            ChatCommand::PatchSelf {
                avatar: Some(Some(url)),
                ..
            },
        ),
    ] = &sent[..]
    else {
        panic!("{}", names(&sent).join(", "));
    };
    assert!(url.starts_with("data:image/webp;base64,UklGR"));
}

#[gpui::test]
fn what_is_copied_is_on_the_clipboard(cx: &mut TestAppContext) {
    let (program, _drawn) = wall(1, cx);
    program.app.update(cx, |app, cx| {
        app.copy_text("https://example.org/f".into(), Some("Link copied"), cx);
    });
    let text = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(text.as_deref(), Some("https://example.org/f"));
    let notices = program.read(cx, |m| m.ui.notices.clone());
    assert_eq!(notices[0].text, "Link copied");

    let bytes = png(30, 30);
    bytes_come(&program, 1, Arc::clone(&bytes), cx);
    program
        .app
        .update(cx, |app, cx| app.copy_picture(&attached(1).url, cx));
    cx.run_until_parked();
    let item = cx.read_from_clipboard().unwrap();
    let [gpui::ClipboardEntry::Image(image)] = item.entries() else {
        panic!("{item:?}");
    };
    assert_eq!(image.bytes, bytes.to_vec());
}

#[gpui::test]
fn only_web_and_mail_links_are_opened(cx: &mut TestAppContext) {
    let program = Program::on("channels", cx);
    let open = |url: &str, cx: &mut TestAppContext| {
        program.app.update(cx, |app, cx| app.open_link(url, cx));
    };
    for url in [
        "file:///etc/passwd",
        "pylon://join?code=A",
        "javascript:1",
        "x",
    ] {
        open(url, cx);
        assert_eq!(cx.opened_url(), None, "{url}");
    }
    open("HTTPS://example.org/a", cx);
    assert_eq!(cx.opened_url().as_deref(), Some("HTTPS://example.org/a"));
}

// ── The harness's side ─────────────────────────────────────────────────────

fn control(program: &Program, line: &str, cx: &mut TestAppContext) {
    let command: ControlCommand = serde_json::from_str(line).expect(line);
    program
        .app
        .update(cx, |app, cx| app.handle_control_command(command, cx));
    cx.run_until_parked();
}

fn dump(program: &Program, cx: &TestAppContext) -> Value {
    program
        .app
        .read_with(cx, |app, _| app.live_stats_json()["chat"].clone())
}

#[gpui::test]
fn the_control_pipe_drives_a_chat(cx: &mut TestAppContext) {
    let program = Program::on("chat", cx);
    program.chat.take();
    control(
        &program,
        r#"{"cmd":"open_channel","channel":"general"}"#,
        cx,
    );
    control(
        &program,
        r#"{"cmd":"type_text","text":"from the pipe"}"#,
        cx,
    );
    let text = &dump(&program, cx)["panes"][0]["chat"]["composer"]["text"];
    assert_eq!(text, "from the pipe");
    program.chat.take();
    control(&program, r#"{"cmd":"send"}"#, cx);
    let sent = program.chat.take();
    assert!(sent.iter().any(|(_, command)| matches!(
        command,
        ChatCommand::SendMessage { content, attachments, .. }
            if content == "from the pipe" && attachments.len() == 2
    )));

    control(
        &program,
        r#"{"cmd":"react","message":"last","emoji":"👍"}"#,
        cx,
    );
    control(&program, r#"{"cmd":"scroll","to":"top"}"#, cx);
    control(&program, r#"{"cmd":"delete_message","message":"1113"}"#, cx);
    let sent = names(&program.chat.take());
    for name in ["1 ToggleReaction", "1 LoadOlder", "1 DeleteMessage"] {
        assert!(sent.contains(&name.to_owned()), "{name}: {sent:?}");
    }

    control(
        &program,
        r#"{"cmd":"open_tab","kind":"files","target":"Games"}"#,
        cx,
    );
    assert_eq!(active_content(&program, cx), Content::Files(101.into()));
    control(
        &program,
        r#"{"cmd":"open_tab","kind":"profile","target":"mia"}"#,
        cx,
    );
    control(&program, r#"{"cmd":"split","side":"right"}"#, cx);
    assert_eq!(dump(&program, cx)["panes"].as_array().unwrap().len(), 2);
    control(&program, r#"{"cmd":"close_tab"}"#, cx);
    assert_eq!(dump(&program, cx)["panes"].as_array().unwrap().len(), 1);
    control(&program, r#"{"cmd":"focus","on":true}"#, cx);
    assert_eq!(dump(&program, cx)["focused"], true);
}

#[gpui::test]
fn a_chat_scrolled_through_its_unread_line_to_the_end_is_read(cx: &mut TestAppContext) {
    let program = Program::on("chat", cx);
    program.chat.take();
    control(&program, r#"{"cmd":"focus","on":true}"#, cx);
    control(&program, r#"{"cmd":"scroll","to":"bottom"}"#, cx);
    let acknowledged =
        |program: &Program| names(&program.chat.take()).contains(&"1 AckRead".into());
    assert!(!acknowledged(&program), "the unread line was not in view");
    control(&program, r#"{"cmd":"scroll","to":"unread"}"#, cx);
    control(&program, r#"{"cmd":"scroll","to":"bottom"}"#, cx);
    assert!(acknowledged(&program));
}

#[gpui::test]
fn a_scroll_from_the_pipe_is_told_to_the_list_of_that_chat(cx: &mut TestAppContext) {
    let program = Program::on("chat-split", cx);
    let told = Rc::new(RefCell::new(Vec::new()));
    let sum = Rc::clone(&told);
    let _subscription = cx.update(|cx| {
        cx.subscribe(&program.app, move |_, scroll: &FeedScroll, _| {
            sum.borrow_mut().push(scroll.clone());
        })
    });
    let pane_of = |channel: u64| {
        program.read(cx, |m| {
            let layout = &m.chat.layout;
            let shown = Content::Chat(channel.into());
            let mut panes = layout.panes().iter();
            let front = |pane: &&_| layout.front_tab(pane).is_some_and(|t| t.content == shown);
            panes.find(front).unwrap().id
        })
    };
    let (general, direct) = (pane_of(GENERAL), pane_of(DIRECT));
    assert_ne!(general, direct);
    for line in [
        r#"{"cmd":"scroll","to":"top","channel":"100"}"#,
        r#"{"cmd":"scroll","to":"bottom","channel":"200"}"#,
        r#"{"cmd":"scroll","to":"unread","channel":"100"}"#,
        // It is in no pane, and has no unread line either.
        r#"{"cmd":"scroll","to":"top","channel":"101"}"#,
        r#"{"cmd":"scroll","to":"unread","channel":"200"}"#,
    ] {
        control(&program, line, cx);
    }
    let scroll = |pane, channel: u64, to| FeedScroll {
        pane,
        channel: channel.into(),
        to,
    };
    assert_eq!(
        *told.borrow(),
        [
            scroll(general, GENERAL, ScrollTo::Top),
            scroll(direct, DIRECT, ScrollTo::Bottom),
            scroll(general, GENERAL, ScrollTo::Unread),
        ]
    );
}

#[test]
fn the_calls_commands_and_the_chats_are_told_apart() {
    let read = |line: &str| serde_json::from_str::<ControlCommand>(line);
    assert_eq!(read(r#"{"cmd":"leave"}"#).unwrap(), ControlCommand::Leave);
    assert_eq!(
        read(r#"{"cmd":"press","key":"ctrl-w"}"#).unwrap(),
        ControlCommand::Chat(ChatControl::Press {
            key: "ctrl-w".into()
        })
    );
    assert!(read(r#"{"cmd":"no_such_command"}"#).is_err());
}

#[gpui::test]
fn the_dump_says_what_a_chat_shows(cx: &mut TestAppContext) {
    let program = Program::on("chat", cx);
    program.hear(
        ChatEvent::MessageCreated(message(DIRECT, 9100, "hello")),
        cx,
    );
    program.act(
        Action::Desk(DeskAction::Say("Something was said".into())),
        cx,
    );
    let dump = dump(&program, cx);
    assert_eq!(dump["session"], true);
    assert_eq!(dump["title"], "Pylon HQ | Joined as chris");
    assert_eq!(dump["badge"], 1);
    assert_eq!(dump["notices"][0], "Something was said");
    assert_eq!(dump["inbox"]["entries"][0]["channel"], "200");
    assert!(
        dump["desktop"]
            .as_array()
            .unwrap()
            .iter()
            .any(|request| request["request"] == "notify"
                && request["key"] == "dm:200"
                && request["body"] == "hello")
    );

    let pane = &dump["panes"][0];
    let kinds: Vec<_> = pane["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["kind"])
        .collect();
    assert_eq!(kinds, ["chat", "chat"]);
    let chat = &pane["chat"];
    assert_eq!(chat["channel"], "100");
    assert_eq!(chat["typing"], Value::Null, "that was long ago");
    assert_eq!(chat["divider_after"], "1122");
    assert_eq!(chat["composer"]["reply_to"], "1130");
    assert_eq!(chat["composer"]["files"][0]["name"], "screenshot.png");
    let rows = chat["rows"].as_array().unwrap();
    let kind = |kind: &str| rows.iter().filter(|row| row["kind"] == kind).count();
    assert!(kind("message") >= 15 && kind("day") >= 1 && kind("new") == 1);
    let last = rows.last().unwrap();
    assert_eq!(last["id"], "1132");
    assert_eq!(last["author_name"], "mia");
    assert_eq!(last["mentions_me"], true);
}

#[gpui::test]
fn without_a_harness_nothing_that_was_written_is_in_the_statistics(cx: &mut TestAppContext) {
    let program = Program::on("chat", cx);
    program.app.update(cx, |app, _| app.desk.log = None);
    let stats = program.app.read_with(cx, |app, _| app.live_stats_json());
    assert!(stats.get("chat").is_none());
}

#[gpui::test]
fn a_link_previews_picture_goes_with_the_preview(cx: &mut TestAppContext) {
    let (program, _drawn) = wall(1, cx);
    bytes_come(&program, 1, png(20, 20), cx);
    let elsewhere = cx.add_window(|_, _| Blank);
    program
        .app
        .update(cx, |app, _| app.desk.window = Some(elsewhere.into()));
    let shows = |embeds: Vec<pylon_chat_api::Embed>| ChatEvent::MessageUpdated {
        channel: GENERAL.into(),
        message: Message {
            embeds,
            ..message(GENERAL, 8001, "")
        },
    };
    let held = |cx: &TestAppContext| program.app.read_with(cx, |app, _| app.pictures_held());
    // The same picture, now shown by a preview.
    let preview = pylon_chat_api::Embed {
        title: None,
        description: None,
        url: None,
        image: None,
        thumbnail: Some(pylon_chat_api::EmbedMedia {
            url: attached(1).url,
            width: None,
            height: None,
        }),
        video: None,
    };
    program.hear(shows(vec![preview]), cx);
    assert_eq!(held(cx), 1);
    program.hear(shows(Vec::new()), cx);
    assert_eq!(held(cx), 0);
}

#[derive(Default)]
struct RecordingTileLayer {
    placed: Mutex<Vec<(TileId, TilePlacement)>>,
    unbound: Mutex<Vec<TileId>>,
}

impl TileLayerOps for RecordingTileLayer {
    fn bind_sink(&self, _tile: TileId, _sink: SinkId) {}

    fn unbind_tile(&self, tile: TileId) {
        self.unbound.lock().unwrap().push(tile);
    }

    fn place(&self, tile: TileId, placement: TilePlacement) {
        self.placed.lock().unwrap().push((tile, placement));
    }
}

#[gpui::test]
fn toggling_self_preview_off_hides_self_tile_while_it_stays_in_strip(cx: &mut TestAppContext) {
    use pylon_call_api::{
        ChannelInfo, ChannelKind, ClientInfo, Directory, Presence, RemoteVideo, StreamInfo,
        StreamKey, WatchState,
    };
    use pylon_client_state::TileVisualState;

    let now = Instant::now();
    let me: ClientId = 1.into();
    let mia: ClientId = MIA.into();
    let ch: ChannelId = GENERAL.into();
    let mia_screen = TileKey {
        client: mia.clone(),
        source: VideoSource::Screen,
    };
    let my_screen = TileKey {
        client: me.clone(),
        source: VideoSource::Screen,
    };
    let stream_key: StreamKey =
        serde_json::from_value(Value::String("stream-mia".into())).expect("stream key");

    let mut model = ClientModel::new_at(now, START_MS);
    let _ = model.event(
        ClientEvent::Account(AccountState::Online {
            me: me.clone(),
            server: "pylon.example:8443".into(),
            link: EventLink::Connected,
        }),
        now,
    );
    let mut clients = BTreeMap::new();
    for (id, name) in [(me.clone(), "chris"), (mia.clone(), "mia")] {
        clients.insert(
            id,
            ClientInfo {
                name: name.into(),
                presence: Presence::Online,
                avatar: None,
            },
        );
    }
    let _ = model.event(
        ClientEvent::Directory(Arc::new(Directory {
            server_name: "Pylon HQ".into(),
            channels: vec![ChannelInfo {
                id: ch.clone(),
                name: "General".into(),
                kind: ChannelKind::Voice,
                participants: Vec::new(),
                icon: None,
            }],
            clients,
            voice: BTreeMap::new(),
            streams: vec![StreamInfo {
                key: stream_key.clone(),
                owner: mia.clone(),
                channel: ch.clone(),
                viewers: vec![me.clone()],
            }],
        })),
        now,
    );
    let _ = model.event(
        ClientEvent::Call(CallState {
            phase: CallPhase::Connected { channel: ch },
            ..Default::default()
        }),
        now,
    );
    let _ = model.event(
        ClientEvent::Video(vec![RemoteVideo {
            tile: mia_screen.clone(),
            stream: Some(stream_key),
            paused: false,
            watch: WatchState::Yes,
            sink: Some(SinkId(2)),
            codec: Some("H264".into()),
        }]),
        now,
    );
    let _ = model.event(
        ClientEvent::Share(ShareState::Live {
            paused: false,
            options: None,
            preview: Some(SinkId(1)),
            codec: "H264".into(),
            hardware: false,
            width: 1280,
            height: 720,
        }),
        now,
    );
    let _ = model.host(
        HostChange::PictureSize(mia_screen.clone(), (1920, 1080)),
        now,
    );
    let _ = model.host(HostChange::PictureSize(my_screen.clone(), (1280, 720)), now);
    let _ = model.act(Action::SelectStage, now);
    let _ = model.act(Action::FocusTile(mia_screen.clone()), now);
    assert!(!model.ui.strip_collapsed);
    assert!(model.laid_out().contains(&my_screen));

    let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
    let layer = RecordingTileLayer::default();

    let self_tile_id = app.update(cx, |app, _| {
        let _ = app.sync_tiles_with(Some(&layer));
        assert!(app.bound_sinks.contains_key(&my_screen));
        *app.tile_ids.get(&my_screen).expect("self tile id")
    });

    layer.placed.lock().unwrap().clear();
    layer.unbound.lock().unwrap().clear();

    let touched = app.update(cx, |app, _| {
        let _ = app.model.act(
            Action::WatchTile {
                tile: my_screen.clone(),
                on: false,
            },
            Instant::now(),
        );
        assert!(app.model.laid_out().contains(&my_screen));
        let self_visual = app
            .model
            .stage_tiles(Instant::now())
            .into_iter()
            .find(|t| t.key == my_screen)
            .map(|t| t.visual);
        assert_eq!(self_visual, Some(TileVisualState::Unwatched));
        app.sync_tiles_with(Some(&layer))
    });

    assert!(touched, "hiding self preview must mark the layer touched");
    assert!(
        layer.unbound.lock().unwrap().is_empty(),
        "self preview sink stays bound while sharing"
    );
    let placed = layer.placed.lock().unwrap();
    assert!(
        placed
            .iter()
            .any(|(id, p)| *id == self_tile_id && !p.visible),
        "self tile must be placed visible=false when its hole stops mounting, got {placed:?}"
    );
    assert!(
        !placed
            .iter()
            .any(|(id, p)| *id == self_tile_id && p.visible),
        "self tile must not be placed visible=true after preview is hidden, got {placed:?}"
    );
}

#[test]
fn startup_video_output_survives_initial_layer_failure_unless_no_video() {
    use pylon_call_core::{DecodeProbe, DecodedFrame, FrameOutput, SurfaceLayout};

    fn output_of(layout: SurfaceLayout) -> CustomVideoOutput {
        struct Nothing;
        impl FrameOutput<DecodedFrame> for Nothing {
            fn present(&mut self, _frame: pylon_media::video::present::PresentedFrame) {}
            fn sink_removed(&mut self, _sink: SinkId) {}
        }
        CustomVideoOutput {
            output: Box::new(Nothing),
            device: None,
            layout,
            on_feedback: None,
        }
    }

    let probe = DecodeProbe {
        decode: Vec::new(),
        surfaces: true,
    };

    // Transient startup layer failure without --no-video still wires the builder so recovery works.
    let current = CurrentLayer::<SurfaceLayout>::new(None);
    let mut builder = startup_video_output(false, current.clone(), output_of)
        .expect("video_output builder must stay wired when initial open_layer fails");
    assert!(builder(&probe, &DecodeAdapter::System).is_err());

    current.set(Some(SurfaceLayout::Linear));
    assert_eq!(
        builder(&probe, &DecodeAdapter::System).map(|out| out.layout),
        Ok(SurfaceLayout::Linear)
    );

    // Explicit --no-video stays audio-only even if a layer were present.
    assert!(startup_video_output(true, current, output_of).is_none());
}

#[gpui::test]
fn begin_quit_closes_recovery_so_scheduled_open_never_runs(cx: &mut TestAppContext) {
    let program = Program::on_its_own_cores("in-call", cx);
    let opened = Arc::new(AtomicBool::new(false));
    let opened_in_driver = Arc::clone(&opened);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    program.app.update(cx, |app, _cx| {
        app.exit_ready = false;
        app.recovery = RecoveryDriver::new(
            move |_| {
                opened_in_driver.store(true, Ordering::Release);
                Err("should not open while quitting".into())
            },
            move |attempted| {
                let _ = done_tx.send(attempted);
            },
        );
        assert!(
            app.recovery
                .trigger(Instant::now(), "lost", || {})
                .is_some(),
            "recovery attempt should start"
        );
    });

    assert!(!program.app.update(cx, |app, cx| app.begin_quit(cx)));
    assert!(program.app.read_with(cx, |app, _| app.is_leaving_to_quit()));
    // Wait long enough for the 250 ms retry settle delay to pass.
    let _ = done_rx.recv_timeout(Duration::from_secs(2));
    assert!(
        !opened.load(Ordering::Acquire),
        "begin_quit must close recovery before the scheduled open runs"
    );
    program
        .app
        .update(cx, |app, _| app.recovery.stop(GPU_OPEN_DEADLINE));
}

#[test]
fn finish_layer_attempt_while_quitting_shuts_down_layer_instead_of_returning_it() {
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone)]
    struct TrackLayer(Arc<AtomicUsize>);

    impl LayerShutdown for TrackLayer {
        fn shutdown(&self) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }

    let shutdowns = Arc::new(AtomicUsize::new(0));
    let shutdowns_open = Arc::clone(&shutdowns);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut driver = RecoveryDriver::new(
        move |_| Ok(TrackLayer(Arc::clone(&shutdowns_open))),
        move |attempted| {
            let _ = done_tx.send(attempted);
        },
    );

    driver.trigger(Instant::now(), "lost", || {}).unwrap();
    let attempted = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(driver.unfinished());
    assert!(finish_layer_attempt(true, &mut driver, attempted, Instant::now()).is_none());
    assert_eq!(shutdowns.load(Ordering::Acquire), 1);
    assert!(!driver.unfinished());

    driver.trigger(Instant::now(), "lost again", || {}).unwrap();
    let attempted = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(
        finish_layer_attempt(false, &mut driver, attempted, Instant::now()),
        Some(Recovered::Layer { .. })
    ));
    assert_eq!(shutdowns.load(Ordering::Acquire), 1);
    driver.stop(GPU_OPEN_DEADLINE);
}

#[test]
fn startup_video_device_reports_active_layer_device_unless_no_video() {
    let adapter = DecodeAdapter::Named("/dev/dri/renderD129".into());
    let current = CurrentLayer::<VideoDevice>::new(None);
    let source = startup_video_device(false, current.clone(), Clone::clone)
        .expect("video device source must be wired when video is enabled");
    assert_eq!(source(), None);

    current.set(Some(VideoDevice::Adapter(adapter.clone())));
    assert_eq!(source(), Some(VideoDevice::Adapter(adapter)));

    current.set(Some(VideoDevice::SoftwareOnly));
    assert_eq!(source(), Some(VideoDevice::SoftwareOnly));

    assert!(startup_video_device(true, current, Clone::clone).is_none());
}

#[gpui::test]
fn pop_out_stage_opens_window_and_closes_on_dock_call_end_and_quit(cx: &mut TestAppContext) {
    let mut model = ClientModel::new_at(Instant::now(), START_MS);
    apply_fixture(&mut model, "in-call", Instant::now(), START_MS).expect("in-call fixture");
    let app = cx.new(|cx| ClientApp::new_for_test(model, cx));

    app.update(cx, |app, cx| app.act(Action::PopOutStage, cx));
    cx.run_until_parked();
    app.read_with(cx, |app, _| {
        assert!(app.model().ui.popped_out);
        assert!(app.has_pop_out_window());
        assert_eq!(app.live_stats_json()["popped_out"], true);
        assert_eq!(app.live_stats_json()["pop_out_window_open"], true);
    });

    // Docking back closes the pop-out window and restores main-window stage ownership.
    app.update(cx, |app, cx| app.act(Action::DockStage, cx));
    cx.run_until_parked();
    app.read_with(cx, |app, _| {
        assert!(!app.model().ui.popped_out);
        assert!(!app.has_pop_out_window());
    });

    // Ending the call while popped out docks back and closes the pop-out window.
    app.update(cx, |app, cx| app.act(Action::PopOutStage, cx));
    cx.run_until_parked();
    assert!(app.read_with(cx, |app, _| app.has_pop_out_window()));
    app.update(cx, |app, cx| {
        app.hear_core_for_test(
            ClientEvent::Call(CallState {
                phase: CallPhase::None,
                ..Default::default()
            }),
            cx,
        );
    });
    cx.run_until_parked();
    app.read_with(cx, |app, _| {
        assert!(!app.model().ui.popped_out);
        assert!(!app.has_pop_out_window());
    });

    // Quitting closes the pop-out window cleanly.
    let mut model2 = ClientModel::new_at(Instant::now(), START_MS);
    apply_fixture(&mut model2, "in-call", Instant::now(), START_MS).expect("in-call fixture");
    let app2 = cx.new(|cx| ClientApp::new_for_test(model2, cx));
    app2.update(cx, |app, cx| app.act(Action::PopOutStage, cx));
    cx.run_until_parked();
    assert!(app2.read_with(cx, |app, _| app.has_pop_out_window()));
    let _ = app2.update(cx, |app, cx| app.begin_quit(cx));
    cx.run_until_parked();
    app2.read_with(cx, |app, _| {
        assert!(!app.model().ui.popped_out);
        assert!(!app.has_pop_out_window());
    });
}

#[gpui::test]
fn hide_bound_tiles_hides_every_placed_and_bound_tile_on_outgoing_layer(cx: &mut TestAppContext) {
    let mut model = ClientModel::new_at(Instant::now(), START_MS);
    apply_fixture(&mut model, "in-call", Instant::now(), START_MS).expect("in-call fixture");
    let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
    let recorder = RecordingTileLayer::default();
    app.update(cx, |app, _| {
        app.sync_tiles_with(Some(&recorder));
        let bound_count = app.bound_sinks.len();
        assert!(bound_count > 0);
        assert!(app.hide_bound_tiles_with(&recorder));
        let hidden: Vec<_> = recorder
            .placed
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| !p.visible)
            .map(|(id, _)| *id)
            .collect();
        for tile_id in app.bound_sinks.keys().filter_map(|k| app.tile_id_for(k)) {
            assert!(
                hidden.contains(&tile_id),
                "tile {tile_id:?} was not hidden on outgoing layer"
            );
        }
    });
}

#[test]
fn control_pipe_parses_pop_out_and_dock_back_commands() {
    let pop_out: ControlCommand = serde_json::from_str(r#"{"cmd":"pop_out"}"#).unwrap();
    assert_eq!(pop_out, ControlCommand::PopOut);
    let dock_back: ControlCommand = serde_json::from_str(r#"{"cmd":"dock_back"}"#).unwrap();
    assert_eq!(dock_back, ControlCommand::DockBack);
    let focus: ControlCommand = serde_json::from_str(r#"{"cmd":"focus_pop_out"}"#).unwrap();
    assert_eq!(focus, ControlCommand::FocusPopOut);
}

#[gpui::test]
fn migration_handoff_keeps_passwords_when_keyring_locked_and_converges_to_done_when_unlocked(
    cx: &mut TestAppContext,
) {
    use pylon_client_host::{
        keychain::credential_key,
        migration::{
            LoadOutcome, MigrationPhase, MigrationState, SERVERS_FILE,
            servers::read_servers_linux_with_v11_lookup,
        },
    };
    use pylon_client_state::{MigrationAction, StoredFiles};

    let data_dir = Folder::new("migration-handoff-data");
    let electron_dir = Folder::new("migration-handoff-electron");
    let servers = serde_json::json!([
        { "id": "srv-1", "nickname": "One", "host": "one.example", "username": "ada", "password": "pw-one" },
        { "id": "srv-2", "nickname": "Two", "host": "two.example", "username": "bob", "password": "pw-two" }
    ]);
    std::fs::write(
        electron_dir.0.join(SERVERS_FILE),
        serde_json::json!({ "plain": servers.to_string() }).to_string(),
    )
    .unwrap();
    std::fs::write(
        data_dir.0.join("bookmarks.json"),
        serde_json::json!({
            "bookmarks": [
                { "id": "srv-1", "nickname": "One", "host": "one.example", "username": "ada" },
                { "id": "srv-2", "nickname": "Two", "host": "two.example", "username": "bob" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    MigrationState::files_done(
        electron_dir.0.clone(),
        vec!["srv-1".into(), "srv-2".into()],
        true,
        false,
    )
    .save(&data_dir.0)
    .unwrap();

    // Run 1: keyring is locked/absent (`keys.held = None`).
    let run1 = Program::on("sign-in", cx);
    run1.app.update(cx, |app, cx| {
        app.data_dir = data_dir.0.clone();
        let stored: StoredFiles = read_stored(&data_dir.0);
        let outcome = app.model.load(stored, Instant::now());
        app.finish_outcome(outcome, cx);
        app.init_migration_handoff_with(
            None,
            |dir| read_servers_linux_with_v11_lookup(dir, || Ok(Vec::new())),
            cx,
        );
    });
    run1.keyring_answers(cx);
    run1.keyring_answers(cx);

    // Pending IDs stay in `migration.json` while cleanup remains unavailable.
    let LoadOutcome::Loaded(after_locked) = MigrationState::load(&data_dir.0).unwrap() else {
        panic!("expected Loaded migration state");
    };
    assert_eq!(after_locked.pending_ids(), &["srv-1", "srv-2"]);
    assert!(run1.read(cx, |m| m.host.migration.device_reset_notice));
    assert!(!run1.read(cx, |m| m.host.migration.can_delete_old_electron_data));

    // Even with the keyring locked, migrated passwords stay usable for this session via `Kept::ThisRun`.
    run1.act(Action::Servers(ServerAction::Connect("srv-1".into())), cx);
    let sent = run1.calls.take();
    assert!(sent.iter().any(|cmd| matches!(
        cmd,
        ClientCommand::SignIn { server, user, password }
            if server == "one.example" && user == "ada" && password.expose() == "pw-one"
    )));

    // Run 2: keyring is unlocked (`keys.held = Some(...)`).
    let run2 = Program::on("sign-in", cx);
    run2.keys.borrow_mut().held = Some(HashMap::new());
    run2.app.update(cx, |app, cx| {
        app.data_dir = data_dir.0.clone();
        let stored: StoredFiles = read_stored(&data_dir.0);
        let outcome = app.model.load(stored, Instant::now());
        app.finish_outcome(outcome, cx);
        app.init_migration_handoff_with(
            None,
            |dir| read_servers_linux_with_v11_lookup(dir, || Ok(Vec::new())),
            cx,
        );
    });
    run2.keyring_answers(cx);
    run2.keyring_answers(cx);

    // Both passwords were persisted to the keyring and migration converged to `Done`.
    {
        let keys = run2.keys.borrow();
        let held = keys.held.as_ref().unwrap();
        assert_eq!(
            held.get(&credential_key("srv-1")),
            Some(&("ada".to_owned(), b"pw-one".to_vec()))
        );
        assert_eq!(
            held.get(&credential_key("srv-2")),
            Some(&("bob".to_owned(), b"pw-two".to_vec()))
        );
    }
    let LoadOutcome::Loaded(after_unlocked) = MigrationState::load(&data_dir.0).unwrap() else {
        panic!("expected Loaded migration state");
    };
    assert_eq!(after_unlocked.phase, MigrationPhase::Done);
    assert!(run2.read(cx, |m| m.host.migration.can_delete_old_electron_data));
    assert_eq!(
        run2.read(cx, |m| m.host.migration.old_electron_data_path.clone()),
        Some(electron_dir.0.clone())
    );

    // Dismiss notice and verify persistence.
    run2.act(
        Action::Migration(MigrationAction::DismissDeviceResetNotice),
        cx,
    );
    assert!(!run2.read(cx, |m| m.host.migration.device_reset_notice));
    let LoadOutcome::Loaded(dismissed) = MigrationState::load(&data_dir.0).unwrap() else {
        panic!("expected Loaded migration state");
    };
    assert!(!dismissed.device_reset_notice);

    // Delete old Electron data via model action -> removes folder and clears cleanup availability.
    run2.act(
        Action::Migration(MigrationAction::DeleteOldElectronData),
        cx,
    );
    assert!(!electron_dir.0.exists());
    assert!(!run2.read(cx, |m| m.host.migration.can_delete_old_electron_data));
    assert_eq!(
        run2.read(cx, |m| m.host.migration.old_electron_data_path.clone()),
        None
    );
}

#[gpui::test]
fn manual_password_save_and_bookmark_delete_clear_pending_migration_ids(cx: &mut TestAppContext) {
    use pylon_client_host::migration::{
        LoadOutcome, MigrationPhase, MigrationState, SERVERS_FILE,
        servers::read_servers_linux_with_v11_lookup,
    };
    use pylon_client_state::{
        MigrationAction, StoredFiles, chat::desk::BookmarkForm, servers::ServerForm,
    };

    let data_dir = Folder::new("migration-manual-data");
    let electron_dir = Folder::new("migration-manual-electron");
    let servers = serde_json::json!([
        { "id": "srv-edit", "nickname": "Edit", "host": "e.example", "username": "ada", "password": "old-pw" },
        { "id": "srv-del", "nickname": "Del", "host": "d.example", "username": "bob", "password": "del-pw" }
    ]);
    std::fs::write(
        electron_dir.0.join(SERVERS_FILE),
        serde_json::json!({ "plain": servers.to_string() }).to_string(),
    )
    .unwrap();
    std::fs::write(
        data_dir.0.join("bookmarks.json"),
        serde_json::json!({
            "bookmarks": [
                { "id": "srv-edit", "nickname": "Edit", "host": "e.example", "username": "ada" },
                { "id": "srv-del", "nickname": "Del", "host": "d.example", "username": "bob" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    MigrationState::files_done(
        electron_dir.0.clone(),
        vec!["srv-edit".into(), "srv-del".into()],
        false,
        true,
    )
    .save(&data_dir.0)
    .unwrap();

    // Keyring stays locked so automatic migration does not clear either ID.
    let prog = Program::on("sign-in", cx);
    prog.app.update(cx, |app, cx| {
        app.data_dir = data_dir.0.clone();
        let stored: StoredFiles = read_stored(&data_dir.0);
        let outcome = app.model.load(stored, Instant::now());
        app.finish_outcome(outcome, cx);
        app.init_migration_handoff_with(
            None,
            |dir| read_servers_linux_with_v11_lookup(dir, || Ok(Vec::new())),
            cx,
        );
    });
    prog.keyring_answers(cx);
    prog.keyring_answers(cx);

    assert!(prog.read(cx, |m| m.host.migration.servers_decrypt_failed_notice));
    prog.act(
        Action::Migration(MigrationAction::DismissServersDecryptFailedNotice),
        cx,
    );
    assert!(!prog.read(cx, |m| m.host.migration.servers_decrypt_failed_notice));

    // User manually saves a new password for `srv-edit` -> removes `srv-edit` from pending_ids.
    prog.act(
        Action::Servers(ServerAction::OpenDialog(ServerForm::Edit(
            "srv-edit".into(),
        ))),
        cx,
    );
    prog.act(
        Action::Servers(ServerAction::SaveEdit {
            form: BookmarkForm {
                nickname: "Edit".into(),
                host: "e.example".into(),
                username: "ada".into(),
            },
            password: Some(Secret::new("new-pw".into())),
        }),
        cx,
    );
    let LoadOutcome::Loaded(after_edit) = MigrationState::load(&data_dir.0).unwrap() else {
        panic!("expected Loaded");
    };
    assert_eq!(after_edit.pending_ids(), &["srv-del"]);

    // User deletes `srv-del` -> removes `srv-del` and transitions migration to `Done`.
    prog.act(Action::Servers(ServerAction::Delete("srv-del".into())), cx);
    let LoadOutcome::Loaded(after_delete) = MigrationState::load(&data_dir.0).unwrap() else {
        panic!("expected Loaded");
    };
    assert_eq!(after_delete.phase, MigrationPhase::Done);
    assert!(!after_delete.servers_decrypt_failed_notice);
    assert!(prog.read(cx, |m| m.host.migration.can_delete_old_electron_data));
}
