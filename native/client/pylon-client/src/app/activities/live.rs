//! The program without a window on a running server: signed in through the call core, a room opened
//! by the model's own action, joined, and left with its tab and at the end of the program. Built
//! only with the `live` feature, and needs an account and a channel nobody else uses:
//!
//!   PYLON_LIVE_USER=... PYLON_LIVE_PASSWORD=... PYLON_LIVE_CHANNEL=<id> \
//!     cargo test -p pylon-client --features live live:: -- --nocapture
//!
//! PYLON_LIVE_SERVER is the server's plain HTTP address, 127.0.0.1:3000 unless given. It signs in
//! once, enters no call, uses no sound device, and signs out, whatever became of the rest.

use std::env;

use gpui::{AppContext as _, Entity, TestAppContext};
use pylon_call_api::{AccountState, ClientCommand, Secret};
use pylon_call_core::{AudioBackend, ClientConfig, TestRoutes, client::run_client_with_lifecycle};
use pylon_chat_api::ChannelId;
use pylon_chat_core::{ChatConfig, chat_channel, run_chat};
use pylon_client_state::{
    Action, ActivityAction, ClientModel, TabAction, activities::ActivityAccess,
    chat::layout::Content,
};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::app::{ChannelCore, Wake, testing::Folder};

const ACTIVITY: &str = "tic_tac_toe";
const PATIENCE: Duration = Duration::from_secs(20);

type Checked<T> = Result<T, String>;

struct Live {
    app: Entity<ClientApp>,
    wakes: UnboundedReceiver<Wake>,
}

impl Live {
    fn start(server: &str, folder: &Folder, cx: &mut TestAppContext) -> Self {
        let (wake_tx, wakes) = unbounded_channel();
        let (commands, command_rx) = unbounded_channel();
        let (chat, inbox) = chat_channel();
        let on_lifecycle = chat.lifecycle_sink();
        let config = ClientConfig {
            settings_path: folder.0.join("settings.json"),
            device_name: "Rooms live".into(),
            video_output: None,
            on_refresh_token: None,
            audio_backend: AudioBackend::Test,
            via: TestRoutes {
                api_base: Some(format!("http://{server}")),
                ws_url: Some(format!("ws://{server}/ws?v=1")),
                ..TestRoutes::default()
            },
        };
        let chat_config = ChatConfig {
            device_name: "Rooms live".into(),
            api_base: Some(format!("http://{server}")),
        };
        let (core_tx, chat_tx) = (wake_tx.clone(), wake_tx.clone());
        let thread = std::thread::Builder::new()
            .stack_size(pylon_call_core::CALL_STACK)
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_stack_size(pylon_call_core::CALL_STACK)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                let on_chat: pylon_chat_api::ChatEventSink = Arc::new(move |epoch, event| {
                    let _ = chat_tx.send(Wake::Chat(epoch, Box::new(event)));
                });
                runtime.spawn(run_chat(chat_config, inbox, on_chat));
                runtime.block_on(run_client_with_lifecycle(
                    config,
                    "0.0.0 (test)".into(),
                    on_lifecycle,
                    command_rx,
                    Arc::new(move |event| {
                        let _ = core_tx.send(Wake::Core(event));
                    }),
                ));
            })
            .expect("a thread");
        let app = cx.new(|cx| {
            let model = ClientModel::new_at(Instant::now(), 1_700_000_000_000);
            let mut app = ClientApp::new_for_test(model, cx);
            app.core = Some(Arc::new(ChannelCore { tx: commands }));
            app.chat = Some(Arc::new(chat));
            app.core_thread = Some(thread);
            app.activities = ActivityRuntime::new(Arc::new(move |epoch, heard| {
                let _ = wake_tx.send(Wake::Activities(epoch, heard));
            }));
            app
        });
        Self { app, wakes }
    }

    fn act(&self, action: Action, cx: &mut TestAppContext) {
        self.app.update(cx, |app, cx| app.act(action, cx));
        cx.run_until_parked();
    }

    /// Lets the program hear what comes until `wanted` gives something.
    fn until<T>(
        &mut self,
        what: &str,
        cx: &mut TestAppContext,
        wanted: impl Fn(&ClientApp) -> Option<T>,
    ) -> Checked<T> {
        let started = Instant::now();
        loop {
            while let Ok(wake) = self.wakes.try_recv() {
                self.app
                    .update(cx, |app, cx| app.process_wake_batch(vec![wake], cx));
                cx.run_until_parked();
            }
            if let Some(found) = self.app.read_with(cx, |app, _| wanted(app)) {
                println!("{what}: {} ms", started.elapsed().as_millis());
                return Ok(found);
            }
            if started.elapsed() > PATIENCE {
                let said = self.app.read_with(cx, |app, _| {
                    let notices = app.model.ui.notices.iter();
                    notices.map(|it| it.text.clone()).collect::<Vec<_>>()
                });
                return Err(format!("no {what}; the program said {said:?}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Opens a room and waits until we are in it.
    fn open(&mut self, channel: &ChannelId, cx: &mut TestAppContext) -> Checked<RoomId> {
        let open = ActivityAction::Open {
            channel: channel.clone(),
            activity_id: ACTIVITY.into(),
        };
        self.act(Action::Activity(open), cx);
        let room = self.until("room joined", cx, |app| {
            let mut sessions = app.model.activities.sessions().iter();
            sessions.find_map(|(id, session)| {
                (session.facts.status == RoomStatus::Joined).then(|| id.clone())
            })
        })?;
        self.until("room in the server's list", cx, |app| {
            let rooms = app.model.activities.rooms();
            rooms.iter().any(|it| it.id == room).then_some(())
        })?;
        Ok(room)
    }

    /// Waits until the server has closed a room we left, which it does once nobody is in it.
    fn closed(&mut self, room: &RoomId, cx: &mut TestAppContext) -> Checked<()> {
        self.until("room closed by the server", cx, |app| {
            let rooms = app.model.activities.rooms();
            (!rooms.iter().any(|it| it.id == *room)).then_some(())
        })
    }

    fn check(&mut self, channel: &ChannelId, cx: &mut TestAppContext) -> Checked<()> {
        self.until("right to open a room", cx, |app| {
            let listed = app.model.activities.catalogue().iter();
            let has_it = listed.into_iter().any(|it| it.id == ACTIVITY);
            let allowed = app.model.activity_access(channel) == ActivityAccess::Allowed;
            (has_it && allowed).then_some(())
        })?;

        let room = self.open(channel, cx)?;
        let content = Content::Activity(room.clone());
        let tab = self.app.read_with(cx, |app, _| {
            assert!(app.activity_room(&room).is_some());
            app.model.chat.layout.find(&content)
        });
        let tab = tab.ok_or("the room has no tab")?;
        self.act(Action::Tabs(TabAction::Close(tab)), cx);
        self.app.read_with(cx, |app, _| {
            assert!(app.activity_room(&room).is_none());
            assert!(app.model.activities.sessions().is_empty());
        });
        self.until("session ended", cx, |app| {
            app.activities.has_left().then_some(())
        })?;
        self.closed(&room, cx)?;

        // The way out, but still signed in, to see what the server makes of it.
        let room = self.open(channel, cx)?;
        let started = Instant::now();
        self.app.update(cx, |app, _| app.activities.end());
        while !self.app.read_with(cx, |app, _| app.activities.has_left()) {
            if started.elapsed() > LEAVE_WAIT_LIMIT {
                return Err("the room was not left in the time the way out has".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("left at the end: {} ms", started.elapsed().as_millis());
        self.closed(&room, cx)
    }

    /// Ends whatever room of ours is still open, and signs out.
    fn clean_up(&mut self, me: &ChannelId, cx: &mut TestAppContext) -> Checked<()> {
        let (rest, ours) = self.app.read_with(cx, |app, _| {
            let rooms = app.model.activities.rooms().iter();
            let ours = rooms.filter(|room| room.creator == *me);
            let ours: Vec<RoomId> = ours.map(|room| room.id.clone()).collect();
            let epoch = app.model.chat.messages.epoch();
            let chat = app.chat.as_ref().expect("a chat core");
            (epoch.map(|epoch| chat.activities(epoch)), ours)
        });
        if let Some(rest) = rest {
            for room in &ours {
                // It goes out though its answer is not waited for.
                drop(rest.end_room(room));
                println!("ended a room that was left open");
            }
        }
        self.app
            .read_with(cx, |app, _| app.send_command(ClientCommand::SignOut));
        self.until("signed out", cx, |app| {
            let account = &app.model.core.account;
            matches!(account, AccountState::SignedOut(_)).then_some(())
        })?;
        ours.is_empty()
            .then_some(())
            .ok_or_else(|| "a room was left open".into())
    }
}

#[gpui::test]
fn a_room_opened_in_the_program_is_joined_and_left_with_its_tab_and_at_the_end(
    cx: &mut TestAppContext,
) {
    let var = |name: &str| env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let (user, password) = (var("PYLON_LIVE_USER"), var("PYLON_LIVE_PASSWORD"));
    let channel = ChannelId::parse(&var("PYLON_LIVE_CHANNEL")).expect("a channel id");
    let server = env::var("PYLON_LIVE_SERVER").unwrap_or_else(|_| "127.0.0.1:3000".to_owned());

    let folder = Folder::new("rooms-live");
    let mut live = Live::start(&server, &folder, cx);
    let sign_in = Action::SignIn {
        server,
        user,
        password: Secret::new(password),
    };
    live.act(sign_in, cx);
    let me = live.until("signed in", cx, |app| match &app.model.core.account {
        AccountState::Online { me, .. } => Some(me.clone()),
        _ => None,
    });
    let outcome = me.and_then(|me| {
        let checked = live.check(&channel, cx);
        let cleaned = live.clean_up(&me, cx);
        checked.and(cleaned)
    });
    live.app.update(cx, |app, _| {
        app.send_command(ClientCommand::Shutdown);
        if let Some(thread) = app.core_thread.take() {
            let _ = thread.join();
        }
    });
    outcome.unwrap();
}
