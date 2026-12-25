// The messages of one chat in one pane: the list, what lies over it (the unread bar, the pill back to
// the newest message) and the line under it that says who is typing.
//
// Mounted by `chat_view.rs` between the call bar and the composer, one view for each pane that has
// the chat in front: made when its tab comes to the front, dropped when another takes its place.
//
// The model builds the rows and tells what changed among them ONCE (`update_rows`), which goes into
// GPUI's list, so that the heights it measured survive. `place` keeps the list where it was while
// that happens. What is told to the model (that the list is at its foot, that the unread line was
// seen, that a page is due) comes from the finished layout of each frame and goes out after it.
//
// What a message has of its own is drawn by `message_row.rs`, with the reactions and the reply line in
// the folder here. The bar over a message, the search, the scrollbar and the editor inside a message
// are parts of this view, one file each.

mod activities;
mod editor;
mod handover;
mod hover_bar;
mod over;
mod place;
mod polls;
pub(crate) mod reactions;
pub(crate) mod reply_line;
mod scrollbar;
mod search_bar;
mod selection;
#[cfg(test)]
mod tests;
mod texts;

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    time::Duration,
};

use gpui::{
    AnyElement, App, Bounds, Context, EntityId, EventEmitter, Instant, Pixels, Point, Task, Window,
    div, prelude::*, px,
};
use pylon_call_api::ChannelId;
use pylon_chat_api::{Attachment, Epoch, MessageId};
use pylon_client_state::{
    Action, Changed, ChatAction, ClientModel,
    chat::{
        layout::{Content, PaneId},
        messages::{Edge, JumpMode, Landing, LoadKind, Window as Loaded},
        rows::{MessageBody, Row, RowId, RowsChange},
    },
    embeds::{EmbedRow, shown_attachments},
};
use pylon_ui::{
    motion::{Arrivals, EASE, Moves, SETTLE, down, moves, shifted},
    theme,
};

pub(crate) use handover::KeyboardCall;
pub(crate) use search_bar::Marks;
pub(crate) use texts::selection;

use crate::{
    app::{FeedScroll, ScrollTo},
    views::{attachment_inline, connection::ViewApp, embed_card, menus, message_row},
};
use activities::ActivityCards;
use editor::Editing;
use hover_bar::{Lit, Pointer};
use place::{FeedList, Keeper, LinePlace, Place, Reach, Target};
use polls::Cards;
use reactions::ReactionMotion;
use search_bar::SearchBar;
use texts::Texts;

/// Nearer than this to an end that goes on, its next page is asked for.
const PAGE_WITHIN: f32 = 400.0;
/// Further than this from the newest message, there is a way back to it.
const PILL_BEYOND: f32 = 160.0;
/// How far down the list the unread line lands.
const UNREAD_AT: f32 = 0.3;
/// How long the message a jump went to stays marked.
const FLASH: Duration = Duration::from_millis(1200);
/// A first page that comes sooner than this never shows that it was waited for.
const LOADER_AFTER: Duration = Duration::from_millis(150);
/// How long a new message slides into its place, and from how far under it.
const SLIDE: Duration = Duration::from_millis(240);
const SLIDE_FROM: f32 = 10.0;
/// More new messages at once than this were missed, not written just now: none of them slides.
const MOST_SLIDING: usize = 3;
/// Why the "New" line is drawn out of its tag.
#[derive(Clone, Copy)]
enum NewLine {
    /// It came to messages that were on show.
    Comes,
    /// It was there, and a jump landed on it.
    JumpedTo,
}

impl NewLine {
    const fn lasts(self) -> Duration {
        Duration::from_millis(match self {
            Self::Comes => 350,
            Self::JumpedTo => 240,
        })
    }
}

/// How long the messages take to fade in where others have taken their place.
const SWAP_FADE: Duration = Duration::from_millis(160);

/// The user did something in the feed after which they write: the chat's composer is to have the
/// keyboard.
pub(crate) struct ComposerWanted;

impl EventEmitter<ComposerWanted> for ChatFeedView {}

/// The loaded messages as they were when the rows last changed.
struct Before {
    swaps: u64,
    at_latest: bool,
    newest: Option<MessageId>,
}

/// The first page, while there is nothing else to show.
struct FirstLoad {
    /// It has taken long enough to say so.
    slow: bool,
    _timer: Task<()>,
}

/// What lies over the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Over {
    /// "New messages above", and whether the way there is being loaded.
    unread_bar: Option<bool>,
    pill: Option<Pill>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pill {
    Latest,
    New,
    Loading,
}

pub struct ChatFeedView {
    app: ViewApp,
    pane: PaneId,
    channel: ChannelId,
    place: Place,
    texts: Texts,
    /// The list has the model's rows. Until then the model may think it has rows of an earlier view.
    filled: bool,
    before: Option<Before>,
    /// A message arrived under what is on screen.
    new_below: bool,
    /// Back to the newest messages, asked for and not there yet.
    returning: bool,
    /// The landing taken last.
    landed: Option<u64>,
    /// To be told once the list has been laid out.
    land_told: Option<u64>,
    /// The message that lights up, and how many did before it.
    flash: Option<(MessageId, u64)>,
    flashes: u64,
    flash_over: Option<Task<()>>,
    search: Option<SearchBar>,
    editing: Option<Editing>,
    /// Where the list was laid out last.
    bounds: Bounds<Pixels>,
    pointer: Option<Pointer>,
    /// The message with the bar over it.
    lit: Option<Lit>,
    /// The scrollbar while it is held.
    scrolls: Option<scrollbar::Held>,
    /// Hears when opening this chat has brought the keyboard here.
    call: KeyboardCall,
    /// The message the left button went down on last: a selection there is, began in this one.
    pressed_in: Option<MessageId>,
    drag: Option<selection::Drag>,
    /// The rows of a selection over several messages.
    picked: Option<selection::Picked>,
    painter: EntityId,
    first_load: Option<FirstLoad>,
    cards: Cards,
    activities: ActivityCards,
    /// The messages with files, and what the heights of their files were when they were measured.
    files: Vec<(MessageId, Vec<Attachment>)>,
    /// The same of the messages with link previews.
    embeds: Vec<(MessageId, Vec<EmbedRow>)>,
    stamps: HashMap<MessageId, u64>,
    /// What the model was last told, and of which rows: it forgets when they are replaced.
    told_at_foot: Option<(bool, u64, Option<Epoch>)>,
    told_seen: Option<MessageId>,
    /// What this frame's time is. The list may ask for a row several times in one frame.
    now: Instant,
    /// What the rows were measured in.
    typeface: theme::Typeface,
    /// The messages that slide into their place.
    arrivals: Arrivals<MessageId>,
    reaction_motion: ReactionMotion,
    /// Since when the "New" line is drawn out of its tag, and in which way.
    new_line: Option<(Instant, NewLine)>,
    /// Since when the messages fade in, and for how long.
    fade: Option<(Instant, Duration)>,
    /// Pictures of these heights under messages with files, in the place of real ones.
    #[cfg(test)]
    pictures: HashMap<MessageId, u16>,
}

impl ChatFeedView {
    pub(crate) fn new(
        app: ViewApp,
        pane: PaneId,
        channel: ChannelId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let call = KeyboardCall::new(&app, pane, cx);
        app.subscribe(cx, |feed: &mut Self, changed, cx| {
            if changed.intersects(Changed::TABS) && feed.call.heard(&feed.app, cx) {
                cx.notify();
            }
            // A menu that opens or closes takes the bar over a message away or gives it back.
            let watched =
                Changed::CHAT_FEED | Changed::TYPING | Changed::OVERLAY | Changed::ACTIVITIES;
            if changed.intersects(watched) {
                cx.notify();
            }
        })
        .detach();
        match &app {
            ViewApp::Live(program) => cx
                .subscribe(program, |feed, _, scroll: &FeedScroll, cx| {
                    if scroll.pane == feed.pane && scroll.channel == feed.channel {
                        feed.scroll_for_harness(scroll.to, cx);
                    }
                })
                .detach(),
            #[cfg(test)]
            ViewApp::Test(_) => {}
        }
        Self {
            app,
            pane,
            channel,
            place: Place::new(),
            texts: Texts::default(),
            filled: false,
            before: None,
            new_below: false,
            returning: false,
            landed: None,
            land_told: None,
            flash: None,
            flashes: 0,
            flash_over: None,
            search: None,
            editing: None,
            bounds: Bounds::default(),
            pointer: None,
            lit: None,
            scrolls: None,
            call,
            pressed_in: None,
            drag: None,
            picked: None,
            painter: cx.entity_id(),
            first_load: None,
            cards: Cards::default(),
            activities: ActivityCards::default(),
            files: Vec::new(),
            embeds: Vec::new(),
            stamps: HashMap::new(),
            told_at_foot: None,
            told_seen: None,
            now: cx.background_executor().now(),
            typeface: theme::look().typeface,
            arrivals: Arrivals::new(SLIDE),
            reaction_motion: ReactionMotion::default(),
            new_line: None,
            fade: None,
            #[cfg(test)]
            pictures: HashMap::new(),
        }
    }

    fn tell(&self, action: ChatAction, cx: &mut App) {
        self.app.act(Action::Chat(action), cx);
    }

    /// Whether the keyboard belongs into this pane when the chat asks for it: the chat may be in the
    /// other one too.
    fn leads(&self, m: &ClientModel) -> bool {
        let layout = &m.chat.layout;
        let active = layout.active_pane_id();
        let front = layout.pane(active).and_then(|pane| layout.front_tab(pane));
        let has_chat = front.is_some_and(|tab| tab.content == Content::Chat(self.channel.clone()));
        active == self.pane || !has_chat
    }

    // ── Before a layout ────────────────────────────────────────────────────

    fn update_rows(&self, cx: &mut App) -> RowsChange {
        match &self.app {
            ViewApp::Live(app) => {
                app.update(cx, |app, _| app.update_rows(self.pane, &self.channel))
            }
            #[cfg(test)]
            ViewApp::Test(store) => store.update(cx, |store, _| {
                let now = std::time::Instant::now();
                store.model.update_rows(self.pane, &self.channel, now)
            }),
        }
    }

    /// Brings the list to the model's rows.
    fn take_rows(&mut self, cx: &mut Context<Self>) {
        let change = self.update_rows(cx);
        let refill = !self.filled || matches!(change, RowsChange::Reset);
        let edited = matches!(&change, RowsChange::Edit(edit) if !edit.is_empty());
        let had_line = self.place.index_of(&RowId::New).is_some();
        if refill || edited {
            let (ids, files, embeds, activities) = self.app.read_model(cx, |m| {
                let rows = m.rows(self.pane, &self.channel);
                let held = m.chat.messages.window(&self.channel).rows();
                let with_files = held.iter().filter(|held| !held.attachments.is_empty());
                let messages = rows.iter().filter_map(Row::message);
                let with_embeds = messages.filter(|row| !row.embeds.is_empty());
                (
                    rows.iter().map(|row| row.id.clone()).collect(),
                    with_files
                        .map(|held| {
                            let shown = shown_attachments(held).cloned().collect();
                            (held.id.clone(), shown)
                        })
                        .collect(),
                    with_embeds
                        .map(|row| (row.id.clone(), row.embeds.clone()))
                        .collect(),
                    held.iter()
                        .filter(|held| held.activity.is_some())
                        .map(|held| held.id.clone())
                        .collect(),
                )
            });
            self.files = files;
            self.embeds = embeds;
            self.activities.messages = activities;
            match change {
                RowsChange::Edit(edit) if !refill => self.place.edit(&edit, ids),
                _ => {
                    self.place.reset(ids);
                    self.new_below = false;
                }
            }
            self.filled = true;
            self.drop_gone_selection(cx);
            self.drop_changed_span(cx);
        }
        let before = self.take_window(cx);
        if let Some(before) = before.filter(|_| edited && !refill) {
            self.note_arrivals(&before, cx);
            let same_part = (self.before.as_ref()).is_some_and(|now| now.swaps == before.swaps);
            if same_part && !had_line && self.place.index_of(&RowId::New).is_some() {
                self.new_line = Some((self.now, NewLine::Comes));
            }
        }
    }

    /// The share of the "New" line that is drawn and the opacity of its tag, and whether they still
    /// change.
    fn new_line(&mut self, cx: &App) -> ((f32, f32), bool) {
        let now = self.now;
        self.new_line = self.new_line.filter(|(since, way)| {
            moves(Moves::NewMessages, cx) && now.saturating_duration_since(*since) < way.lasts()
        });
        let Some((since, way)) = self.new_line else {
            return ((1.0, 1.0), false);
        };
        let gone = now.saturating_duration_since(since).as_secs_f32();
        let there = SETTLE.at(gone / way.lasts().as_secs_f32());
        let drawn = match way {
            NewLine::Comes => (there, there),
            NewLine::JumpedTo => (0.4 + 0.6 * there, 1.0),
        };
        (drawn, true)
    }

    /// Has messages slide in that were written while the newest ones were loaded: not a page of
    /// older ones, and not what another part of the history shows.
    fn note_arrivals(&mut self, before: &Before, cx: &App) {
        let Some(after) = &self.before else {
            return;
        };
        let live = before.swaps == after.swaps && before.at_latest && after.at_latest;
        if !live || !moves(Moves::NewMessages, cx) {
            return;
        }
        let newest = before.newest.as_ref().map(MessageId::as_u64);
        let ids = self.place.ids().iter().rev();
        let new: Vec<MessageId> = ids
            .filter_map(|row| match row {
                RowId::Message(id) => Some(id),
                _ => None,
            })
            .take_while(|id| newest.is_none_or(|newest| id.as_u64() > newest))
            .take(MOST_SLIDING + 1)
            .cloned()
            .collect();
        if new.len() <= MOST_SLIDING {
            for id in new {
                self.arrivals.arrive(id, self.now);
            }
        }
    }

    /// Ends a selection whose message is no longer among the loaded ones, deleted or let go of:
    /// held on, it would show again should the message be loaded once more.
    fn drop_gone_selection(&mut self, cx: &mut Context<Self>) {
        let Some(message) = &self.pressed_in else {
            return;
        };
        let held = self.app.read_model(cx, |m| {
            let window = m.chat.messages.window(&self.channel);
            window.message(message).is_some()
        });
        if !held {
            self.pressed_in = None;
            selection(cx).clear_in(cx.entity_id(), cx);
        }
    }

    /// Whether to follow what the loaded messages have become. Gives back what they were.
    fn take_window(&mut self, cx: &mut Context<Self>) -> Option<Before> {
        let (reach, now, loading, failed) = self.app.read_model(cx, |m| {
            let held = m.chat.messages.window(&self.channel);
            (
                Reach {
                    at_start: held.at_start(),
                    at_latest: held.at_latest(),
                },
                Before {
                    swaps: held.swaps(),
                    at_latest: held.at_latest(),
                    newest: held.newest_id().cloned(),
                },
                held.loading(),
                held.error() == Some(Edge::Latest),
            )
        });
        self.place.set_reach(reach);
        if self.returning && loading != Some(LoadKind::Latest) {
            self.returning = false;
            if reach.at_latest && !failed {
                self.place.go_to_foot();
            }
        }
        if let Some(before) = &self.before {
            let age = |id: &Option<MessageId>| id.as_ref().map(|id| id.as_u64());
            let live = before.swaps == now.swaps && before.at_latest && now.at_latest;
            if live && !self.place.follows() && age(&now.newest) > age(&before.newest) {
                self.new_below = true;
            }
            if before.swaps != now.swaps {
                self.fade_in(SWAP_FADE, self.now);
            }
        }
        self.before.replace(now)
    }

    /// Has the messages fade in from `now` on.
    pub(crate) fn fade_in(&mut self, lasts: Duration, now: Instant) {
        self.fade = Some((now, lasts));
    }

    /// How much of the messages is seen while they fade in, else `None`.
    fn faded(&mut self, cx: &App) -> Option<f32> {
        let now = self.now;
        self.fade = self.fade.filter(|(since, lasts)| {
            moves(Moves::SwitchViews, cx) && now.saturating_duration_since(*since) < *lasts
        });
        let (since, lasts) = self.fade?;
        let gone = now.saturating_duration_since(since);
        Some(EASE.at(gone.as_secs_f32() / lasts.as_secs_f32()))
    }

    /// Goes to where a jump leads, once it is among the rows.
    fn take_landing(&mut self, cx: &mut Context<Self>) {
        let target = self.app.read_model(cx, |m| {
            let landing = m.chat.messages.landing(&self.channel)?;
            let held = m.chat.messages.window(&self.channel);
            if Some(landing.nonce) == self.landed || held.loading() == Some(LoadKind::Jump) {
                return None;
            }
            let target = self.target(landing, held)?;
            Some((target, landing.clone()))
        });
        let Some((target, landing)) = target else {
            return;
        };
        self.place.land(target);
        self.landed = Some(landing.nonce);
        if matches!(landing.mode, JumpMode::Unread) && self.place.index_of(&RowId::New).is_some() {
            self.new_line = Some((self.now, NewLine::JumpedTo));
        }
        self.land_told = Some(landing.nonce);
        self.new_below = false;
        self.returning = false;
        if landing.mode == JumpMode::Message {
            self.light_up(landing.message, cx);
        }
    }

    /// Has a message light up and fade.
    fn light_up(&mut self, message: MessageId, cx: &mut Context<Self>) {
        self.flashes += 1;
        self.flash = Some((message, self.flashes));
        self.flash_over = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            let _ = this.update(cx, |this, cx| {
                this.flash = None;
                cx.notify();
            });
        }));
    }

    fn target(&self, landing: &Landing, held: &Loaded) -> Option<Target> {
        let row = match landing.mode {
            JumpMode::Message => Some(RowId::Message(landing.message.clone())),
            JumpMode::Unread if self.place.index_of(&RowId::New).is_some() => Some(RowId::New),
            JumpMode::Unread => {
                let rows = held.rows();
                let after = |id: &MessageId| id.as_u64() > landing.message.as_u64();
                rows.iter()
                    .find(|row| after(&row.id))
                    .or(rows.last())
                    .map(|row| RowId::Message(row.id.clone()))
            }
        };
        let row = row.filter(|row| self.place.index_of(row).is_some())?;
        Some(match landing.mode {
            JumpMode::Message => Target {
                row,
                at: 0.5,
                middle: true,
            },
            JumpMode::Unread => Target {
                row,
                at: UNREAD_AT,
                middle: false,
            },
        })
    }

    /// Has the rows measured again whose files are of another height than they were.
    fn take_heights(&mut self, cx: &mut Context<Self>) {
        let files = std::mem::take(&mut self.files);
        let mut stamps = HashMap::with_capacity(files.len() + self.embeds.len());
        let mut of_embeds = HashMap::with_capacity(self.embeds.len());
        for (message, embeds) in &self.embeds {
            let mut stamp = DefaultHasher::new();
            let place = embed_card::Place {
                app: &self.app,
                pane: self.pane,
                view: self.painter,
                channel: &self.channel,
                message,
            };
            for embed in embeds {
                embed_card::height_stamp(&place, embed, cx).hash(&mut stamp);
            }
            of_embeds.insert(message.clone(), stamp.finish());
        }
        let without_files: Vec<(MessageId, Vec<Attachment>)> = self
            .embeds
            .iter()
            .filter(|(message, _)| files.iter().all(|(with_files, _)| with_files != message))
            .map(|(message, _)| (message.clone(), Vec::new()))
            .collect();
        for (message, files) in files.iter().chain(&without_files) {
            let mut stamp = DefaultHasher::new();
            of_embeds.get(message).hash(&mut stamp);
            for file in files {
                attachment_inline::height_stamp(&self.app, &self.channel, file, cx)
                    .hash(&mut stamp);
            }
            #[cfg(test)]
            self.pictures.get(message).hash(&mut stamp);
            let stamp = stamp.finish();
            if self.stamps.get(message).is_some_and(|was| *was != stamp)
                && let Some(index) = self.place.index_of(&RowId::Message(message.clone()))
            {
                self.place.remeasure(index);
            }
            stamps.insert(message.clone(), stamp);
        }
        self.stamps = stamps;
        self.files = files;
    }

    /// While something is selected in a message, that has the keyboard, and its key copies it. So the
    /// message stays laid out when it is scrolled out of sight.
    fn take_selection(&mut self, window: &Window, cx: &mut Context<Self>) {
        let pressed = self.pressed_in.clone().map(RowId::Message);
        let kept = self.place.kept(Keeper::Selection);
        if kept == pressed.as_ref() {
            return;
        }
        let was_kept = kept.is_some();
        let focus = selection(cx).focus_handle(cx);
        let row = pressed.filter(|_| focus.is_focused(window));
        if was_kept || row.is_some() {
            let row = row.map(|row| (row, focus));
            self.place.keep_laid_out(Keeper::Selection, row);
        }
    }

    /// Has the rows measured again whose reactions take another room, and says whether any move.
    fn take_chips(&mut self) -> bool {
        let (other_room, moving) = self.reaction_motion.begin_frame(self.now);
        for message in other_room {
            if let Some(index) = self.place.index_of(&RowId::Message(message)) {
                self.place.remeasure(index);
            }
        }
        moving
    }

    fn take_first_load(&mut self, cx: &mut Context<Self>) {
        if self.place.ids() != [RowId::FirstLoad] {
            self.first_load = None;
        } else if self.first_load.is_none() {
            let timer = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LOADER_AFTER).await;
                let _ = this.update(cx, |this: &mut Self, cx| {
                    if let Some(first) = &mut this.first_load {
                        first.slow = true;
                        cx.notify();
                    }
                });
            });
            self.first_load = Some(FirstLoad {
                slow: false,
                _timer: timer,
            });
        }
    }

    // ── In a layout ────────────────────────────────────────────────────────

    /// A row of the list, asked for by the list itself.
    fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let found = self.app.read_model(cx, |m| {
            let row: Row = m.rows(self.pane, &self.channel).get(index)?.clone();
            let held = m.chat.messages.window(&self.channel);
            let message = row.message().and_then(|row| held.message(&row.id));
            let files =
                message.map_or_else(Vec::new, |held| shown_attachments(held).cloned().collect());
            let text = row.message().and_then(|row| {
                let has_text = matches!(row.body, MessageBody::Text | MessageBody::Poke { .. });
                let source = message.map_or("", |held| held.content.as_str());
                (has_text && !source.is_empty()).then(|| {
                    let beside = message_row::stands_beside(row, message_row::is_compact(m));
                    self.texts
                        .get(row.fingerprint, beside, row.emoji, || source.to_owned())
                })
            });
            Some((row, files, text, message_row::is_compact(m)))
        });
        let Some((row, files, text, compact)) = found else {
            return div().into_any_element();
        };
        let (editor, marks, lit) = match &row.id {
            RowId::Message(id) => (
                self.render_editor(id, cx),
                self.marks_of(id),
                self.is_under_its_bar(id),
            ),
            _ => (None, None, false),
        };
        let there = row.message().map_or(&[][..], |row| &row.reactions);
        let chips = match &row.id {
            RowId::Message(id) => {
                let pops = moves(Moves::NewMessages, cx);
                let (chips, began) = self.reaction_motion.chips(id, there, pops, self.now);
                if began {
                    window.request_animation_frame();
                }
                chips
            }
            _ => Vec::new(),
        };
        let flash = self.flash.as_ref().and_then(|(message, nonce)| {
            matches!(&row.id, RowId::Message(id) if id == message).then_some(*nonce)
        });
        let new_line = self.new_line(cx).0;
        let with_files = !files.is_empty();
        let poll = (row.message().filter(|row| row.poll.is_some()))
            .map(|row| self.held_for_card(&row.id, message_row::beside_the_text(row, compact)));
        let activity = match row.message() {
            Some(message) if matches!(message.body, MessageBody::Activity { .. }) => {
                self.activity_of(&message.id, window, cx)
            }
            _ => None,
        };
        let draw = message_row::Draw {
            app: &self.app,
            feed: cx.entity(),
            pane: self.pane,
            channel: &self.channel,
            compact,
            files,
            text,
            flash,
            editor,
            marks,
            lit,
            chips,
            new_line,
            poll,
            activity,
        };
        let drawn = message_row::render_row(draw, &row, window, cx);
        let mut drawn = self.washed(index, &row, with_files, compact, drawn);
        if let RowId::Message(id) = &row.id
            && let Some(gone) = self.arrivals.progress(id, self.now)
        {
            // Its layout stays the row's own, so nothing that is measured or held moves with it.
            let there = SETTLE.at(gone);
            let by = down(SLIDE_FROM * (1.0 - there));
            drawn = shifted(drawn, by, there).into_any_element();
        }
        #[cfg(test)]
        if let RowId::Message(id) = &row.id
            && let Some(height) = self.pictures.get(id)
        {
            let picture = div().h(px(f32::from(*height)));
            return div().child(drawn).child(picture).into_any_element();
        }
        drawn
    }

    /// The list stands: what lies over it, with the place of the bar over a message, and what the model
    /// is to know. It is told after the frame.
    fn laid_out(
        &mut self,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) -> (AnyElement, Option<Bounds<Pixels>>) {
        self.follow_voters(cx);
        self.lit = self.find_lit(bounds, cx);
        self.bounds = bounds;
        if self.drag.is_some() {
            // The rows may have moved under a pointer that stands still.
            let feed = cx.entity();
            cx.defer(move |cx| feed.update(cx, |feed, cx| feed.follow_drag(cx)));
        }
        let mut tell = Vec::new();
        let (above, below) = (self.place.above(), self.place.below());
        if self.place.follows() {
            self.new_below = false;
        }
        let line = self.place.line_place(&RowId::New);
        let has_line = self.place.index_of(&RowId::New).is_some();
        let in_sight = self.place.in_sight();
        let over = self.app.read_model(cx, |m| {
            let messages = &m.chat.messages;
            let held = messages.window(&self.channel);
            let settled = held.settled_at_latest();

            let at_foot = settled && in_sight && below < place::FOLLOWS_WITHIN;
            let told = (at_foot, held.swaps(), messages.epoch());
            if self.told_at_foot != Some(told) {
                self.told_at_foot = Some(told);
                tell.push(ChatAction::AtBottom {
                    pane: self.pane,
                    channel: self.channel.clone(),
                    at_bottom: at_foot,
                });
            }

            let near = px(PAGE_WITHIN);
            let older = held.wants_older() && above < near;
            let newer = held.wants_newer() && below < near;
            if newer && (!older || below < above) {
                tell.push(ChatAction::LoadNewer(self.channel.clone()));
            } else if older {
                tell.push(ChatAction::LoadOlder(self.channel.clone()));
            }

            // The rows are about to be replaced: where their line is says nothing.
            let replaced = matches!(held.loading(), Some(LoadKind::Latest | LoadKind::Jump))
                || held.error() == Some(Edge::Latest);
            let mut unread_bar = None;
            let divider = messages.divider(&self.channel).filter(|d| !d.seen);
            if divider.is_none() {
                self.told_seen = None;
            }
            if let Some(divider) = divider {
                let line = if divider.starts_above {
                    Some(LinePlace::Above)
                } else {
                    line
                };
                if line == Some(LinePlace::Above) {
                    unread_bar = Some(held.loading() == Some(LoadKind::Jump));
                }
                let nothing_to_see = !has_line && !divider.starts_above && held.at_latest();
                if in_sight
                    && !replaced
                    && (line == Some(LinePlace::InView) || nothing_to_see)
                    && self.told_seen.as_ref() != Some(&divider.after)
                {
                    self.told_seen = Some(divider.after.clone());
                    tell.push(ChatAction::DividerSeen {
                        channel: self.channel.clone(),
                        after: divider.after,
                    });
                }
            }

            let pill = (below > px(PILL_BEYOND) || !held.at_latest()).then(|| {
                if !held.at_latest() && held.loading() == Some(LoadKind::Latest) {
                    Pill::Loading
                } else if self.new_below || held.missed_live() {
                    Pill::New
                } else {
                    Pill::Latest
                }
            });
            Over { unread_bar, pill }
        });
        if let Some(nonce) = self.land_told.take() {
            tell.push(ChatAction::Landed {
                channel: self.channel.clone(),
                nonce,
            });
        }
        if !tell.is_empty() {
            let app = self.app.clone();
            cx.defer(move |cx| {
                for action in tell {
                    app.act(Action::Chat(action), cx);
                }
            });
        }
        let bar = self.lit.as_ref().map(|lit| lit.bar);
        (self.render_over(over, cx), bar)
    }

    /// The right button on a message: its menu, for the pointer's place in the window.
    pub(crate) fn open_menu_of(
        &mut self,
        message: &MessageId,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        // Asked now: opening the menu may take the selection's keyboard, and a press in it the rest.
        let selected = (self.pressed_in.as_ref() == Some(message) || self.is_picked(message))
            .then(|| selection(cx).selected_text(cx))
            .flatten();
        menus::message::open(
            &self.app,
            self.channel.clone(),
            message.clone(),
            selected,
            at,
            cx,
        );
    }

    // ── What the user does over the list ───────────────────────────────────

    /// The pill: to the newest message, which may have to be loaded first.
    fn go_to_latest(&mut self, cx: &mut Context<Self>) {
        let (at_latest, loading) = self.app.read_model(cx, |m| {
            let held = m.chat.messages.window(&self.channel);
            (held.at_latest(), held.loading() == Some(LoadKind::Latest))
        });
        if at_latest {
            self.place.go_to_foot();
            self.new_below = false;
        } else if !loading {
            self.new_below = false;
            self.tell(ChatAction::JumpToPresent(self.channel.clone()), cx);
            self.returning = true;
        }
        cx.emit(ComposerWanted);
        cx.notify();
    }

    /// What a harness scrolls, which has no pointer. The model has heard of it already, the page
    /// that is to be loaded included.
    fn scroll_for_harness(&mut self, to: ScrollTo, cx: &mut Context<Self>) {
        let row = match to {
            ScrollTo::Top => self.place.ids().first().cloned().map(|row| (row, 0.0)),
            ScrollTo::Unread => self
                .place
                .index_of(&RowId::New)
                .map(|_| (RowId::New, UNREAD_AT)),
            ScrollTo::Bottom => {
                let at_latest = self
                    .app
                    .read_model(cx, |m| m.chat.messages.window(&self.channel).at_latest());
                if at_latest {
                    self.place.go_to_foot();
                }
                self.returning = !at_latest;
                self.new_below = false;
                None
            }
        };
        if let Some((row, at)) = row {
            self.place.land(Target {
                row,
                at,
                middle: false,
            });
        }
        cx.notify();
    }

    fn go_to_unread(&mut self, cx: &mut Context<Self>) {
        let on_the_way = self.app.read_model(cx, |m| {
            m.chat.messages.window(&self.channel).loading() == Some(LoadKind::Jump)
        });
        if !on_the_way {
            self.tell(ChatAction::JumpToUnread(self.channel.clone()), cx);
        }
        cx.emit(ComposerWanted);
    }

    fn mark_as_read(&mut self, cx: &mut Context<Self>) {
        self.tell(ChatAction::MarkRead(self.channel.clone()), cx);
        cx.emit(ComposerWanted);
    }
}

impl Render for ChatFeedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.now = cx.background_executor().now();
        // Where the user scrolled to is measured in the rows as they were.
        self.scroll_with_drag(window, cx);
        self.place.follow_scroll();
        self.take_rows(cx);
        self.take_picked(cx);
        let chips_move = self.take_chips();
        self.take_heights(cx);
        self.take_activities(cx);
        let typeface = theme::look().typeface;
        if std::mem::replace(&mut self.typeface, typeface) != typeface {
            self.place.remeasure_all();
        }
        self.take_editing(window, cx);
        self.take_polls(window, cx);
        self.take_selection(window, cx);
        self.take_landing(cx);
        self.take_search(window, cx);
        self.take_first_load(cx);
        if self.call.answer(&self.app, window, cx) {
            cx.emit(ComposerWanted);
        }
        let selector = format!("chat-feed-{}", self.channel.as_str());
        let list = if self.first_load.is_some() {
            self.render_first_load(cx)
        } else {
            FeedList::new(cx.entity()).into_any_element()
        };
        let faded = self.faded(cx);
        let list = match faded {
            Some(there) => shifted(list, down(0.0), there).into_any_element(),
            None => list,
        };
        let line_moves = self.new_line(cx).1;
        if self.arrivals.sweep(self.now) || chips_move || line_moves || faded.is_some() {
            window.request_animation_frame();
        }
        div()
            .on_key_down(cx.listener(Self::escape_selects_nothing))
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .text_size(px(theme::TEXT_MD))
            .text_color(theme::text_2())
            .child(
                div()
                    .debug_selector(move || selector)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list)
                    .children(self.render_search(cx)),
            )
            .children(self.render_mentions())
            .children(self.render_voters(window, cx))
            .child(self.render_typing(cx))
    }
}
