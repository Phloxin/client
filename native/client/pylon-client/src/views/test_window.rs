// The whole window over a model fed by made-up events, for tests that click and type in it.
//
// The server has the channels General (100), Games (101) and AFK (102), and the people chris (us,
// 1), mia (2), ana (3) and ben (4). There is a direct chat with mia (200) and a group with mia and
// ana (201).

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    Point, TestAppContext, VisualTestContext, point, px, size,
};
use pylon_call_api::{
    AccountState, CallPhase, CallState, ChannelId, ChannelInfo, ChannelKind, ClientEvent, ClientId,
    ClientInfo, Directory, EventLink, NativeSettings, Presence, RemoteVideo, SinkId, TileKey,
    VideoSource, VoiceInfo, WatchState,
};
use pylon_chat_api::{ChatEvent, ServerLimits};
use pylon_client_state::{
    Action, ClientModel, HostChange, TabAction,
    chat::layout::{Content, Layout, PaneId, TabId},
};

use crate::{
    app::ClientApp,
    root::{FrameStats, RootView},
};

pub(crate) const GENERAL: u64 = 100;
pub(crate) const GAMES: u64 = 101;
pub(crate) const DM_MIA: u64 = 200;
pub(crate) const GROUP: u64 = 201;
pub(crate) const ME: u64 = 1;
pub(crate) const MIA: u64 = 2;
pub(crate) const ANA: u64 = 3;

pub(crate) fn chat(channel: u64) -> Content {
    Content::Chat(channel.into())
}

pub(crate) fn screen_of(client: u64) -> TileKey {
    TileKey {
        client: client.into(),
        source: VideoSource::Screen,
    }
}

fn person(name: &str, presence: Presence) -> ClientInfo {
    ClientInfo {
        name: name.into(),
        presence,
        avatar: None,
    }
}

pub(crate) fn directory() -> Directory {
    let channel = |id: u64, name: &str, kind, participants: &[u64]| ChannelInfo {
        id: id.into(),
        name: name.into(),
        kind,
        participants: participants.iter().map(|&id| id.into()).collect(),
        icon: None,
    };
    Directory {
        server_name: "Pylon HQ".into(),
        channels: vec![
            channel(GENERAL, "General", ChannelKind::Voice, &[]),
            channel(GAMES, "Games", ChannelKind::Voice, &[]),
            channel(102, "AFK", ChannelKind::Voice, &[]),
            channel(DM_MIA, "", ChannelKind::Direct, &[ME, MIA]),
            channel(GROUP, "", ChannelKind::Direct, &[ME, MIA, ANA]),
        ],
        clients: BTreeMap::from([
            (ME.into(), person("chris", Presence::Online)),
            (MIA.into(), person("mia", Presence::Online)),
            (ANA.into(), person("ana", Presence::Away)),
            (4.into(), person("ben", Presence::Offline)),
        ]),
        voice: BTreeMap::new(),
        streams: Vec::new(),
    }
}

/// Connected, with the directory and the chat's session.
pub(crate) fn connected() -> ClientModel {
    let now = Instant::now();
    let mut model = signed_out();
    let _ = model.event(
        ClientEvent::Account(AccountState::Online {
            me: ME.into(),
            server: "test.local".into(),
            link: EventLink::Connected,
        }),
        now,
    );
    let _ = model.event(ClientEvent::Directory(Arc::new(directory())), now);
    for event in [
        ChatEvent::SessionOpened { me: ME.into() },
        ChatEvent::ServerLimits(ServerLimits::default()),
        ChatEvent::ReadyChat {
            was_resync: false,
            read_states: BTreeMap::new(),
            channel_last_message: BTreeMap::new(),
            extras: BTreeMap::new(),
            rooms: Vec::new(),
            server_clock_offset_ms: None,
        },
    ] {
        let _ = model.chat_event(1, event, now);
    }
    model
}

pub(crate) fn signed_out() -> ClientModel {
    let mut model = ClientModel::new_at(Instant::now(), 1_700_000_000_000);
    let mut settings = NativeSettings::default();
    settings.interface.user = "chris".into();
    let _ = model.event(ClientEvent::Settings(Arc::new(settings)), Instant::now());
    model
}

/// Puts us in the voice of `channel`.
pub(crate) fn join(model: &mut ClientModel, channel: u64) {
    let now = Instant::now();
    let mut directory = (*model.core.directory).clone();
    let voice = VoiceInfo {
        channel: channel.into(),
        connected: true,
        muted: false,
        deafened: false,
        gagged: false,
        server_deafened: false,
    };
    directory.voice.insert(ME.into(), voice);
    let _ = model.event(ClientEvent::Directory(Arc::new(directory)), now);
    let _ = model.event(
        ClientEvent::Call(CallState {
            phase: CallPhase::Connected {
                channel: channel.into(),
            },
            ..CallState::default()
        }),
        now,
    );
}

/// Pictures of these people's screens arrive.
pub(crate) fn watch(model: &mut ClientModel, clients: &[u64]) {
    let now = Instant::now();
    let videos = clients
        .iter()
        .map(|&client| RemoteVideo {
            tile: screen_of(client),
            stream: None,
            paused: false,
            watch: WatchState::Yes,
            sink: Some(SinkId(client)),
            codec: Some("H264".into()),
        })
        .collect();
    let _ = model.event(ClientEvent::Video(videos), now);
    for &client in clients {
        let _ = model.host(
            HostChange::PictureSize(screen_of(client), (1920, 1080)),
            now,
        );
    }
}

pub(crate) struct TestWindow<'a> {
    pub root: Entity<RootView>,
    pub app: Entity<ClientApp>,
    pub cx: &'a mut VisualTestContext,
}

/// A window of 1280 by 800 over `model`.
pub(crate) fn open(model: ClientModel, cx: &mut TestAppContext) -> TestWindow<'_> {
    open_sized(model, 1280.0, 800.0, cx)
}

pub(crate) fn open_sized(
    model: ClientModel,
    width: f32,
    height: f32,
    cx: &mut TestAppContext,
) -> TestWindow<'_> {
    let (root, cx) = cx.add_window_view(|window, cx| {
        let _ = pylon_ui::init(cx);
        let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
        RootView::new(app, Arc::new(Mutex::new(FrameStats::default())), window, cx)
    });
    let app = root.read_with(cx, |root, _| root.app().clone());
    cx.simulate_resize(size(px(width), px(height)));
    cx.run_until_parked();
    TestWindow { root, app, cx }
}

impl TestWindow<'_> {
    pub fn model<R>(&self, read: impl FnOnce(&ClientModel) -> R) -> R {
        self.app.read_with(&*self.cx, |app, _| read(app.model()))
    }

    pub fn layout(&self) -> Layout {
        self.model(|m| m.chat.layout.clone())
    }

    pub fn act(&mut self, action: Action) {
        self.app.update(self.cx, |app, cx| app.act(action, cx));
        self.cx.run_until_parked();
    }

    pub fn tab(&mut self, action: TabAction) {
        self.act(Action::Tabs(action));
    }

    /// Where the element with this name was drawn in the last frame, if it was.
    pub fn bounds(&mut self, selector: &str) -> Option<Bounds<Pixels>> {
        // The names are given with `debug_selector`, which wants them for good.
        self.cx.debug_bounds(selector.to_owned().leak())
    }

    pub fn shows(&mut self, selector: &str) -> bool {
        self.bounds(selector).is_some()
    }

    pub fn at(&mut self, selector: &str) -> Point<Pixels> {
        self.bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
            .center()
    }

    pub fn click(&mut self, selector: &str) {
        let at = self.at(selector);
        self.click_at(at, MouseButton::Left, 1);
    }

    pub fn click_at(&mut self, position: Point<Pixels>, button: MouseButton, click_count: usize) {
        self.cx
            .simulate_mouse_move(position, None, Modifiers::default());
        self.cx.simulate_event(MouseDownEvent {
            position,
            button,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        self.cx.simulate_event(MouseUpEvent {
            position,
            button,
            modifiers: Modifiers::default(),
            click_count,
        });
        self.cx.run_until_parked();
    }

    /// Both clicks of a double click.
    pub fn double_click(&mut self, selector: &str) {
        let at = self.at(selector);
        self.click_at(at, MouseButton::Left, 1);
        self.click_at(at, MouseButton::Left, 2);
    }

    pub fn right_click(&mut self, selector: &str) {
        let at = self.at(selector);
        self.click_at(at, MouseButton::Right, 1);
    }

    /// Presses at `from` and moves to `to` in steps, still holding.
    pub fn press_and_drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        self.cx
            .simulate_mouse_move(from, None, Modifiers::default());
        self.cx
            .simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        let step = point((to.x - from.x) / 4.0, (to.y - from.y) / 4.0);
        for n in 1..=4 {
            self.drag_to(from + point(step.x * n as f32, step.y * n as f32));
        }
    }

    pub fn drag_to(&mut self, to: Point<Pixels>) {
        self.cx
            .simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        self.cx.run_until_parked();
    }

    pub fn release(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.cx.run_until_parked();
    }

    pub fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    pub fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    /// Gives the keyboard back to the window itself.
    pub fn unfocus(&mut self) {
        let root = self.root.clone();
        self.cx.update(|window, cx| {
            let focus = gpui::Focusable::focus_handle(root.read(cx), cx);
            window.focus(&focus, cx);
        });
        self.cx.run_until_parked();
    }

    /// The tab with this content, in whichever pane.
    pub fn tab_of(&self, content: &Content) -> TabId {
        let layout = self.layout();
        layout
            .panes()
            .iter()
            .flat_map(|pane| &pane.tabs)
            .copied()
            .find(|&tab| layout.tab(tab).is_some_and(|tab| &tab.content == content))
            .unwrap_or_else(|| panic!("no tab shows {content}"))
    }

    pub fn tab_name(&self, content: &Content) -> String {
        format!("tab-{}", self.tab_of(content).0)
    }

    /// What each pane has in front.
    pub fn fronts(&self) -> Vec<Content> {
        let layout = self.layout();
        layout
            .panes()
            .iter()
            .filter_map(|pane| layout.front_tab(pane))
            .map(|tab| tab.content.clone())
            .collect()
    }

    pub fn pane_ids(&self) -> Vec<PaneId> {
        self.layout().panes().iter().map(|pane| pane.id).collect()
    }
}

pub(crate) fn id_of(channel: u64) -> ChannelId {
    channel.into()
}

pub(crate) fn client_of(client: u64) -> ClientId {
    client.into()
}
