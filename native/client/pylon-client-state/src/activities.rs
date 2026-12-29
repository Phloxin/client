//! Activities: the open rooms, the ones we are in, and the videos that play in the chat.
//!
//! Being in a room is having its tab. Whatever takes the tab away, a click, a deleted channel or
//! the end of the session, leaves the room; the tab of a room that is over stays until it is
//! closed, and says why. Nothing here talks to a server or draws: [`ActivityEffect`] is what is to
//! be done, [`ActivityEvent`] what came of it.

mod queries;
mod watch;
mod windows;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use pylon_activities_api::rooms::{
    channel_rooms_deleted, find_room, room_closed, room_opened, room_updated,
};
use pylon_activities_api::{
    ActivityCatalogItem, ActivityRoom, RoomControllerState, RoomFailure, RoomId, RoomStatus,
};
use pylon_chat_api::{ActivityError, ChannelId, ChatEvent, Epoch};

use crate::call::{ConfirmAction, ConfirmDialog};
use crate::chat::layout::{Content, Layout, PaneId, TabId};
use crate::desktop::{ActivityPlayer, FileWrite};
use crate::{Changed, ClientModel, Outcome};

pub use queries::{
    ActivityAccess, ActivityMenu, CardAction, CardButton, LOADING, MenuRoom, NOT_LOADED,
    PoppedOutRoom, UNSUPPORTED,
};
pub use watch::{WATCH_ADDED, WATCH_TOGETHER, WatchButton};
pub use windows::{
    FullscreenTarget, HostWindow, InlineVideo, PlayerId, Popout, PopoutId, PopoutTarget,
};

use watch::Watch;

/// What the views ask of activities, and of the videos in the chat.
#[derive(Debug, Clone)]
pub enum ActivityAction {
    /// Start an activity in a channel.
    Open {
        channel: ChannelId,
        activity_id: String,
    },
    /// "Join" or "Open": the room's tab, joining the room first when we have none.
    Join(RoomId),
    /// Ask whether to end a room for everyone.
    AskEnd(RoomId),

    /// Play a video of the chat in its message, in the place of the one that plays.
    PlayInline {
        pane: PaneId,
        embed: EmbedKey,
    },
    StopInline,
    WatchTogether(EmbedKey),

    /// An activity into a window of its own.
    PopOut(RoomId),
    /// The video that plays in the chat into a window of its own, where it plays on.
    PopOutInline,
    /// Closes the window of an activity and brings its tab to the front.
    BringBack(PopoutId),
    /// The window was closed: an activity is back in its tab, a video is over.
    ClosePopout(PopoutId),
    FocusPopout(PopoutId),

    ToggleFullscreen(FullscreenTarget),
    /// Escape in a pop-out window, or its fullscreen was left from outside.
    LeaveFullscreen(HostWindow),

    /// The volume, mute and subtitles chosen in a player.
    SetPlayer(ActivityPlayer),
}

/// What the program is to do for the activities of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityEffect {
    /// Answer with [`ActivityEvent::Catalogue`].
    LoadCatalogue { req_id: u64 },
    /// Open a room, start its session with the ticket that came with it, and answer with
    /// [`ActivityEvent::Opened`].
    OpenRoom {
        req_id: u64,
        channel: ChannelId,
        activity_id: String,
    },
    /// Ask for a ticket, start the session with it, and answer with [`ActivityEvent::Joined`].
    JoinRoom { req_id: u64, room: ActivityRoom },
    /// End our session in a room.
    LeaveRoom(RoomId),
    /// Close a room for everyone. Only a refusal is answered, with [`ActivityEvent::EndFailed`].
    EndRoom(RoomId),
    /// The open rooms are these now: the sessions follow the list.
    SyncRooms(Vec<ActivityRoom>),
    /// Give a Watch Together room we are in a video, and answer with
    /// [`ActivityEvent::VideoAdded`].
    AddVideo {
        req_id: u64,
        room: RoomId,
        video_id: String,
        title: Option<String>,
    },
    /// Bring this window to the front.
    FocusPopout(PopoutId),
}

/// What came of the effects, and what the rooms' sessions and views say of themselves.
#[derive(Debug, Clone)]
pub enum ActivityEvent {
    Catalogue {
        req_id: u64,
        result: Result<Vec<ActivityCatalogItem>, ActivityError>,
    },
    /// The room is open and its session was started.
    Opened {
        req_id: u64,
        result: Result<ActivityRoom, ActivityError>,
    },
    /// The session of the room was started.
    Joined {
        req_id: u64,
        room: RoomId,
        result: Result<(), ActivityError>,
    },
    EndFailed {
        room: RoomId,
        error: ActivityError,
    },
    /// The error is the text to show.
    VideoAdded {
        req_id: u64,
        result: Result<(), String>,
    },
    /// A session's state changed.
    Session {
        room: RoomId,
        facts: RoomFacts,
    },
    /// Whether a room's player can be heard.
    Audible {
        room: RoomId,
        on: bool,
    },
    /// A room's view asked for fullscreen, or to leave it.
    Fullscreen {
        room: RoomId,
        on: bool,
    },
}

/// What the model needs to know of a room's session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomFacts {
    pub status: RoomStatus,
    /// Leaving now would cost a round.
    pub busy: bool,
    pub close_reason: Option<String>,
    pub failure: Option<RoomFailure>,
}

impl Default for RoomFacts {
    fn default() -> Self {
        Self {
            status: RoomStatus::Connecting,
            busy: false,
            close_reason: None,
            failure: None,
        }
    }
}

impl From<&RoomControllerState> for RoomFacts {
    fn from(state: &RoomControllerState) -> Self {
        Self {
            status: state.status,
            busy: state.busy,
            close_reason: state.close_reason.clone(),
            failure: state.failure,
        }
    }
}

/// A room we are in, or were in until it was over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomSession {
    /// As the list has it, or had it last.
    pub room: ActivityRoom,
    pub facts: RoomFacts,
    pub audible: bool,
    epoch: Epoch,
}

impl RoomSession {
    /// The room is closed, or can never be joined.
    pub fn is_over(&self) -> bool {
        matches!(self.facts.status, RoomStatus::Closed | RoomStatus::Failed)
    }

    fn costs_a_round(&self) -> bool {
        self.facts.busy && !self.is_over()
    }
}

/// A link preview of a message.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EmbedKey {
    pub channel: ChannelId,
    pub message: pylon_chat_api::MessageId,
    /// Its place among the message's previews.
    pub index: usize,
}

/// A user's way of closing tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabClose {
    Tab(TabId),
    Others(TabId),
    ToRight(TabId),
    Pane(PaneId),
}

impl TabClose {
    fn run(self, layout: &mut Layout) -> bool {
        match self {
            Self::Tab(tab) => layout.close(tab),
            Self::Others(tab) => layout.close_others(tab),
            Self::ToRight(tab) => layout.close_to_right(tab),
            Self::Pane(pane) => layout.close_pane(pane),
        }
    }
}

/// A request that has no answer yet.
#[derive(Debug, Clone)]
enum Asked {
    Catalogue,
    Open {
        channel: ChannelId,
        activity_id: String,
    },
    Join(ActivityRoom),
    AddVideo(EmbedKey),
}

/// Everything known of activities, and the videos that play in the chat.
#[derive(Debug, Clone, Default)]
pub struct Activities {
    /// The server speaks the room protocol we do.
    supported: bool,
    /// None until the server has listed them.
    catalogue: Option<Vec<ActivityCatalogItem>>,
    /// The open rooms of the channels we see.
    rooms: Vec<ActivityRoom>,
    sessions: BTreeMap<RoomId, RoomSession>,
    asked: BTreeMap<u64, Asked>,
    watches: BTreeMap<EmbedKey, Watch>,
    inline: Option<InlineVideo>,
    popouts: BTreeMap<PopoutId, Popout>,
    fullscreen: BTreeMap<HostWindow, FullscreenTarget>,
    /// The rooms that are heard and not seen, as the tabs were last told.
    speakers: BTreeSet<RoomId>,
    player: ActivityPlayer,
    /// The number the next player or pop-out takes.
    next_id: u64,
    effects: Vec<(Epoch, ActivityEffect)>,
}

impl Activities {
    pub fn supported(&self) -> bool {
        self.supported
    }

    /// What a room can be opened for. Empty, too, while the server has not listed it.
    pub fn catalogue(&self) -> &[ActivityCatalogItem] {
        self.catalogue.as_deref().unwrap_or_default()
    }

    fn asks_catalogue(&self) -> bool {
        let mut asked = self.asked.values();
        asked.any(|asked| matches!(asked, Asked::Catalogue))
    }

    pub fn rooms(&self) -> &[ActivityRoom] {
        &self.rooms
    }

    /// The rooms we are in.
    pub fn sessions(&self) -> &BTreeMap<RoomId, RoomSession> {
        &self.sessions
    }

    /// The video that plays in the chat.
    pub fn inline(&self) -> Option<&InlineVideo> {
        self.inline.as_ref()
    }

    /// The windows there are to be.
    pub fn popouts(&self) -> &BTreeMap<PopoutId, Popout> {
        &self.popouts
    }

    /// What fills a window that is to be fullscreen.
    pub fn fullscreen(&self, window: HostWindow) -> Option<&FullscreenTarget> {
        self.fullscreen.get(&window)
    }

    pub fn player(&self) -> ActivityPlayer {
        self.player
    }

    fn take_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// A room by id: ours when we are in it, else the list's.
    pub fn room(&self, id: &RoomId) -> Option<&ActivityRoom> {
        let ours = self.sessions.get(id).map(|session| &session.room);
        ours.or_else(|| find_room(&self.rooms, id))
    }

    pub(crate) fn load(&mut self, player: ActivityPlayer) {
        self.player = player.clamped();
    }

    pub(crate) fn take_effects(&mut self) -> Vec<(Epoch, ActivityEffect)> {
        std::mem::take(&mut self.effects)
    }
}

/// What is said of a request the server refused, and the status it did so with.
fn refusal(error: &ActivityError) -> (&str, Option<u16>) {
    match error {
        ActivityError::TooFast => ("You're opening activities too fast", Some(429)),
        ActivityError::ChannelFull => (
            "This channel already has the most activities it can have open",
            Some(409),
        ),
        ActivityError::Forbidden => (queries::FORBIDDEN, Some(403)),
        ActivityError::RoomNotFound => ("Room not found", Some(404)),
        ActivityError::Other(text) => (text, None),
    }
}

impl ClientModel {
    /// Applies what came of an [`ActivityEffect`] or what a room's session says, with the session
    /// of ours it belongs to.
    pub fn activity_event(&mut self, epoch: Epoch, event: ActivityEvent, now: Instant) -> Outcome {
        self.on_activity_event(epoch, event, now);
        self.finish(Changed::EMPTY, Vec::new(), now)
    }

    fn on_activity_event(&mut self, epoch: Epoch, event: ActivityEvent, now: Instant) {
        let live = self.chat.messages.epoch() == Some(epoch);
        match event {
            ActivityEvent::Opened { req_id, result } => {
                let asked = live && self.activities.asked.remove(&req_id).is_some();
                match result {
                    Ok(room) if asked => {
                        let id = room.id.clone();
                        self.enter_room(epoch, room);
                        self.watches_opened(req_id, &id);
                    }
                    // Nobody waits for it any more, and nobody would ever leave it.
                    Ok(room) => self.leave_room(epoch, room.id),
                    Err(error) if asked => {
                        self.watches_failed(req_id);
                        self.say_refusal(&error, now);
                    }
                    Err(_) => {}
                }
            }
            ActivityEvent::Joined {
                req_id,
                room,
                result,
            } => {
                let asked = self.activities.asked.remove(&req_id).filter(|_| live);
                match (asked, result) {
                    (Some(Asked::Join(joined)), Ok(())) => {
                        // It may have changed since it was asked for.
                        let listed = find_room(&self.activities.rooms, &room).cloned();
                        self.enter_room(epoch, listed.unwrap_or(joined));
                        self.watches_opened(req_id, &room);
                    }
                    (_, Ok(())) => self.leave_room(epoch, room),
                    (Some(_), Err(error)) => {
                        self.watches_failed(req_id);
                        if error == ActivityError::RoomNotFound {
                            self.drop_room(&room);
                        }
                        self.say_refusal(&error, now);
                    }
                    (None, Err(_)) => {}
                }
            }
            _ if !live => {}
            ActivityEvent::Catalogue { req_id, result } => {
                if self.activities.asked.remove(&req_id).is_some() {
                    // Without a list the "+" menu says something else now.
                    self.chat.mark(Changed::ACTIVITIES);
                    if let Ok(catalogue) = result {
                        self.activities.catalogue = Some(catalogue);
                        if !self.activities.sessions.is_empty() {
                            // It has the names of their tabs.
                            self.chat.mark(Changed::TABS);
                        }
                    }
                }
            }
            ActivityEvent::EndFailed { error, .. } => self.say_refusal(&error, now),
            ActivityEvent::VideoAdded { req_id, result } => {
                self.on_video_added(req_id, result, now);
            }
            ActivityEvent::Session { room, facts } => {
                if let Some(session) = self.activities.sessions.get_mut(&room)
                    && session.facts != facts
                {
                    session.facts = facts;
                    self.chat.mark(Changed::ACTIVITIES);
                    if session.is_over() {
                        session.audible = false;
                        self.drop_leave_question();
                    }
                }
            }
            ActivityEvent::Audible { room, on } => {
                if let Some(session) = self.activities.sessions.get_mut(&room) {
                    session.audible = on && !session.is_over();
                }
            }
            ActivityEvent::Fullscreen { room, on } => self.room_asks_fullscreen(room, on),
        }
    }

    pub(crate) fn act_on_activities(&mut self, action: ActivityAction) {
        match action {
            ActivityAction::Open {
                channel,
                activity_id,
            } => {
                self.open_room(channel, activity_id);
            }
            ActivityAction::Join(room) => {
                self.join_room(&room);
            }
            ActivityAction::AskEnd(room) => self.ask_end(room),
            ActivityAction::PlayInline { pane, embed } => self.play_inline(pane, embed),
            ActivityAction::StopInline => self.stop_inline(),
            ActivityAction::WatchTogether(embed) => self.watch_together(embed),
            ActivityAction::PopOut(room) => self.pop_out_room(room),
            ActivityAction::PopOutInline => self.pop_out_inline(),
            ActivityAction::BringBack(popout) => self.bring_back(popout),
            ActivityAction::ClosePopout(popout) => self.close_popout(popout),
            ActivityAction::FocusPopout(popout) => {
                if self.activities.popouts.contains_key(&popout) {
                    self.perform(ActivityEffect::FocusPopout(popout));
                }
            }
            ActivityAction::ToggleFullscreen(target) => self.toggle_fullscreen_of(target),
            ActivityAction::LeaveFullscreen(window) => self.leave_activity_fullscreen(window),
            ActivityAction::SetPlayer(player) => {
                let player = player.clamped();
                if self.activities.player != player {
                    self.activities.player = player;
                    self.chat.write(FileWrite::ActivityPlayer(player));
                    self.chat.mark(Changed::ACTIVITIES);
                }
            }
        }
    }

    /// An effect for the live session. Without one there is nobody to do it.
    fn perform(&mut self, effect: ActivityEffect) {
        if let Some(epoch) = self.chat.messages.epoch() {
            self.activities.effects.push((epoch, effect));
        }
    }

    fn ask(&mut self, asked: Asked, effect: impl FnOnce(u64) -> ActivityEffect) -> u64 {
        let req_id = self.chat.request();
        self.activities.asked.insert(req_id, asked);
        self.perform(effect(req_id));
        req_id
    }

    fn say_refusal(&mut self, error: &ActivityError, now: Instant) {
        let (text, status) = refusal(error);
        self.say_error(text, status, now);
    }

    // ── The rooms there are ────────────────────────────────────────────────

    pub(crate) fn on_room_event(&mut self, event: ChatEvent) {
        let rooms = &mut self.activities.rooms;
        let changed = match event {
            ChatEvent::ActivitySupport(support) => {
                let supported = support.supported();
                if self.activities.supported != supported {
                    self.activities.supported = supported;
                    self.chat.mark(Changed::ACTIVITIES);
                    if supported {
                        self.ask_catalogue();
                    }
                }
                false
            }
            ChatEvent::ActivityRoomOpened(room) => room_opened(rooms, room),
            ChatEvent::ActivityRoomUpdated(update) => room_updated(rooms, update),
            ChatEvent::ActivityRoomClosed(closed) => room_closed(rooms, &closed),
            _ => false,
        };
        if changed {
            self.rooms_changed();
        }
    }

    fn ask_catalogue(&mut self) {
        self.ask(Asked::Catalogue, |req_id| ActivityEffect::LoadCatalogue {
            req_id,
        });
    }

    /// Asks again for the server's activities when they could not be had.
    pub(crate) fn ask_missing_catalogue(&mut self) {
        let activities = &self.activities;
        if activities.supported && activities.catalogue.is_none() && !activities.asks_catalogue() {
            self.ask_catalogue();
            self.chat.mark(Changed::ACTIVITIES);
        }
    }

    /// The server's snapshot has these rooms and no others.
    pub(crate) fn set_rooms(&mut self, rooms: Vec<ActivityRoom>) {
        if self.activities.rooms != rooms {
            self.activities.rooms = rooms;
            self.rooms_changed();
        }
    }

    /// The server does not know a room that is still listed.
    fn drop_room(&mut self, room: &RoomId) {
        let rooms = &mut self.activities.rooms;
        let before = rooms.len();
        rooms.retain(|listed| listed.id != *room);
        if rooms.len() != before {
            self.rooms_changed();
        }
    }

    /// A channel was deleted, and its rooms with it, or was hidden from us. The server says nothing
    /// of its rooms from then on, not even that they closed.
    pub(crate) fn drop_rooms_of(&mut self, channel: &ChannelId) {
        if channel_rooms_deleted(&mut self.activities.rooms, channel) {
            self.rooms_changed();
        }
    }

    fn rooms_changed(&mut self) {
        let activities = &mut self.activities;
        for (id, session) in &mut activities.sessions {
            if let Some(room) = find_room(&activities.rooms, id) {
                session.room.clone_from(room);
            }
        }
        let ending = self.ui.confirm.as_ref().is_some_and(|dialog| {
            matches!(&dialog.action, ConfirmAction::EndActivity(room)
                if find_room(&self.activities.rooms, room).is_none())
        });
        if ending {
            self.ui.confirm = None;
            self.chat.mark(Changed::OVERLAY);
        }
        self.chat.mark(Changed::ACTIVITIES);
        self.perform(ActivityEffect::SyncRooms(self.activities.rooms.clone()));
    }

    // ── Going in and out ───────────────────────────────────────────────────

    /// Opens a room where we may. Its request, which is the one on its way when the same is being
    /// opened there already.
    fn open_room(&mut self, channel: ChannelId, activity_id: String) -> Option<u64> {
        let on_its_way = self.activities.asked.iter().find_map(|(req_id, asked)| {
            matches!(asked, Asked::Open { channel: to, activity_id: opening }
                if *to == channel && *opening == activity_id)
            .then_some(*req_id)
        });
        if on_its_way.is_some() {
            return on_its_way;
        }
        if self.activity_access(&channel) != ActivityAccess::Allowed {
            return None;
        }
        let asked = Asked::Open {
            channel: channel.clone(),
            activity_id: activity_id.clone(),
        };
        Some(self.ask(asked, |req_id| ActivityEffect::OpenRoom {
            req_id,
            channel,
            activity_id,
        }))
    }

    /// Goes to a room's tab, or asks to join it. A second request would spoil the ticket of the
    /// first, so while one is on its way that is the one given back.
    pub(crate) fn join_room(&mut self, room: &RoomId) -> Option<u64> {
        if let Some(tab) = self.activity_tab(room) {
            self.uncover_panes();
            let moved = self.chat.layout.activate(tab);
            self.chat.tabs(moved);
            return None;
        }
        if !self.activities.supported {
            return None;
        }
        let on_its_way = self.activities.asked.iter().find_map(|(req_id, asked)| {
            matches!(asked, Asked::Join(joining) if joining.id == *room).then_some(*req_id)
        });
        if on_its_way.is_some() {
            return on_its_way;
        }
        let room = find_room(&self.activities.rooms, room)?.clone();
        let asked = Asked::Join(room.clone());
        Some(self.ask(asked, |req_id| ActivityEffect::JoinRoom { req_id, room }))
    }

    /// We are in a room from here on, in a tab in front.
    fn enter_room(&mut self, epoch: Epoch, room: ActivityRoom) {
        let content = Content::Activity(room.id.clone());
        let session = RoomSession {
            facts: RoomFacts::default(),
            audible: false,
            epoch,
            room,
        };
        let id = session.room.id.clone();
        self.activities.sessions.entry(id).or_insert(session);
        self.uncover_panes();
        self.open_tab(content, true);
        self.chat.mark(Changed::ACTIVITIES);
    }

    fn leave_room(&mut self, epoch: Epoch, room: RoomId) {
        let effects = &mut self.activities.effects;
        effects.push((epoch, ActivityEffect::LeaveRoom(room)));
    }

    /// The tab of a room we are in.
    pub(crate) fn activity_tab(&self, room: &RoomId) -> Option<TabId> {
        self.chat.layout.find(&Content::Activity(room.clone()))
    }

    fn ask_end(&mut self, room: RoomId) {
        if !self.can_end_room(&room) {
            return;
        }
        let name = self.activity_name(&room);
        self.ui.open_menu = None;
        self.ui.confirm = Some(ConfirmDialog {
            title: "End activity".to_owned(),
            body: format!("This ends {name} for everyone in it."),
            confirm_label: "End activity".to_owned(),
            cancel_label: "Cancel".to_owned(),
            action: ConfirmAction::EndActivity(room),
        });
        self.chat.mark(Changed::OVERLAY);
    }

    /// The question about it was answered with yes.
    pub(crate) fn end_room(&mut self, room: RoomId) {
        if self.can_end_room(&room) {
            self.perform(ActivityEffect::EndRoom(room));
        }
    }

    /// Closes tabs, asking first when that would leave a room in the middle of a round.
    pub(crate) fn close_tabs(&mut self, close: TabClose) {
        if !self.closing_costs_a_round(close) {
            return self.close_tabs_now(close);
        }
        self.ui.open_menu = None;
        self.ui.confirm = Some(ConfirmDialog {
            title: String::new(),
            body: "Leaving forfeits the round".to_owned(),
            confirm_label: "Leave".to_owned(),
            cancel_label: "Cancel".to_owned(),
            action: ConfirmAction::LeaveRound(close),
        });
        self.chat.mark(Changed::OVERLAY);
    }

    fn closing_costs_a_round(&self, close: TabClose) -> bool {
        let before = &self.chat.layout;
        let sessions = &self.activities.sessions;
        if !sessions.values().any(RoomSession::costs_a_round) {
            return false;
        }
        let mut after = before.clone();
        close.run(&mut after);
        let kept = after.activity_rooms();
        let lost = before.activity_rooms();
        let mut lost = lost.difference(&kept).filter_map(|room| sessions.get(room));
        lost.any(RoomSession::costs_a_round)
    }

    /// A room is over or was left: the question about its round goes, unless it is about another
    /// one too.
    fn drop_leave_question(&mut self) {
        let dialog = self.ui.confirm.as_ref();
        if let Some(ConfirmAction::LeaveRound(close)) = dialog.map(|dialog| &dialog.action)
            && !self.closing_costs_a_round(*close)
        {
            self.ui.confirm = None;
            self.chat.mark(Changed::OVERLAY);
        }
    }

    pub(crate) fn close_tabs_now(&mut self, close: TabClose) {
        let closed = close.run(&mut self.chat.layout);
        self.chat.tabs(closed);
    }

    // ── Bringing it in step ────────────────────────────────────────────────

    /// The rooms, windows and videos follow the tabs, whatever moved those.
    pub(crate) fn follow_activities(&mut self, now: Instant) {
        self.leave_rooms_without_tab();
        self.follow_inline();
        self.follow_windows();
        self.end_added_marks(now);
        self.look_at_speakers();
    }

    fn leave_rooms_without_tab(&mut self) {
        let tabs = self.chat.layout.activity_rooms();
        if tabs.is_empty() && self.activities.sessions.is_empty() {
            return;
        }
        let known = self.roster_is_here();
        let sessions = self.activities.sessions.iter();
        let left: Vec<(RoomId, Epoch)> = sessions
            .filter(|(id, session)| {
                !tabs.contains(*id) || known && !self.channel_exists(&session.room.channel_id)
            })
            .map(|(id, session)| (id.clone(), session.epoch))
            .collect();
        let any_left = !left.is_empty();
        for (room, epoch) in left {
            self.activities.sessions.remove(&room);
            self.watches_left(&room);
            self.leave_room(epoch, room);
            self.chat.mark(Changed::ACTIVITIES);
        }
        let sessions = &self.activities.sessions;
        let gone = |content: &Content| matches!(content, Content::Activity(room) if !sessions.contains_key(room));
        let pruned = self.chat.layout.prune(gone, false);
        self.chat.tabs(pruned);
        if any_left {
            self.drop_leave_question();
        }
    }

    /// The session is over or the program ends: every room is left, and every window and video
    /// goes. A second call finds nothing left.
    pub(crate) fn end_activities(&mut self) {
        self.leave_activity_fullscreen(HostWindow::Main);
        let dialog = self.ui.confirm.as_ref();
        if dialog.is_some_and(|dialog| {
            matches!(
                dialog.action,
                ConfirmAction::EndActivity(_) | ConfirmAction::LeaveRound(_)
            )
        }) {
            self.ui.confirm = None;
            self.chat.mark(Changed::OVERLAY);
        }
        let before = std::mem::take(&mut self.activities);
        let empty = !before.supported
            && before.rooms.is_empty()
            && before.sessions.is_empty()
            && before.inline.is_none()
            && before.popouts.is_empty();
        self.activities.player = before.player;
        // Neither is used twice, so that nothing old is taken for something new.
        self.activities.next_id = before.next_id;
        self.activities.effects = before.effects;
        for (room, session) in before.sessions {
            self.leave_room(session.epoch, room);
        }
        if !empty {
            self.chat.mark(Changed::ACTIVITIES);
        }
        let pruned = self
            .chat
            .layout
            .prune(|content| matches!(content, Content::Activity(_)), false);
        self.chat.tabs(pruned);
    }
}
