// Selecting text over several messages: which message the pointer has reached, the list that scrolls
// while the pointer is at its edge, what shows that more than the texts is selected, and what is
// copied.
//
// The two ends are kept by the texts' own selection, by message and offset. A drag begins in a
// message's text and that text follows it, until the pointer is on another row: from there on the feed
// tells the selection where it is. What is copied reads as the list does, from top to bottom: names,
// times, day lines and cards with the texts. Reactions are left out.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, KeyDownEvent, Pixels, Point, Window, canvas, div, fill,
    point, prelude::*, px, size,
};
use pylon_call_api::{ChannelId, ClientId};
use pylon_chat_api::{Attachment, MessageId};
use pylon_client_state::{
    ClientModel,
    chat::{
        desk::format_bytes,
        layout::PaneId,
        rows::{Header, Line, MessageBody, MessageRow, Original, Row, RowContent, RowId},
    },
    embeds::shown_attachments,
    polls::text::{FINAL_RESULTS, added_by_text},
};
use pylon_ui::{
    theme,
    widgets::markdown_view::{
        MarkdownOptions, PreparedMarkdown, Reach, SelectedEnd, SelectedSpan, WholeText,
    },
};

use super::{ChatFeedView, selection};
use crate::views::connection::ViewApp;

/// How far a held pointer moves before it drags.
const SLACK: f32 = 4.0;
/// This near to an edge of the list, or beyond it, a drag scrolls.
const EDGE: f32 = 24.0;
/// Pixels in a second for each pixel the pointer is past that line, and the most there are.
const SPEED: f32 = 15.0;
const MOST_SPEED: f32 = 1800.0;
/// A frame that comes later than this scrolls no further than one that came by then.
const LONGEST_FRAME: f32 = 0.05;
/// Over what is selected beside the texts, which have the selection's own colour.
const WASH: f32 = 0.12;

/// The left button is down since a press on the messages.
#[derive(Clone, Copy, Debug)]
pub(super) struct Drag {
    from: Point<Pixels>,
    at: Point<Pixels>,
    /// It is a drag and no longer a click.
    moved: bool,
    /// When the list was last scrolled for it.
    scrolled: Option<gpui::Instant>,
}

/// The rows a selection over several messages begins and ends in, in this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Picked {
    pub first: (usize, SelectedEnd),
    pub last: (usize, SelectedEnd),
}

/// What of a row is selected beside its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wash {
    Whole,
    OverTheText,
    UnderTheText,
}

fn order_of(row: &RowId) -> Option<u64> {
    match row {
        RowId::Message(id) => id.as_u64(),
        _ => None,
    }
}

impl ChatFeedView {
    // ── The pointer ────────────────────────────────────────────────────────

    /// The left button went down. The texts hear of it after this.
    pub(super) fn press_selects(
        &mut self,
        at: Point<Pixels>,
        on_messages: bool,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        self.drag = on_messages.then_some(Drag {
            from: at,
            at,
            moved: false,
            scrolled: None,
        });
        if !on_messages || !shift {
            return;
        }
        let selected = selection(cx);
        let Some(began) = selected.began_in(cx.entity_id(), cx) else {
            return;
        };
        if let Some((order, reach @ Reach::At(_))) = self.reached(at, began, cx)
            && selected
                .place_of(order, cx)
                .is_some_and(|text| text.contains(&at))
        {
            selected.extend_to(order, reach, &self.whole_text(), cx);
        }
    }

    pub(super) fn drag_selects(
        &mut self,
        at: Point<Pixels>,
        holds: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        if !holds {
            // The button went up outside of the window.
            self.release_selects(cx);
            return;
        }
        drag.at = at;
        let way = at - drag.from;
        drag.moved |= f32::from(way.x).hypot(f32::from(way.y)) >= SLACK;
        self.follow_drag(cx);
        selection(cx).take_keyboard(window, cx);
        if self.drag_speed(cx) != 0.0 {
            cx.notify();
        }
    }

    pub(super) fn release_selects(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            // The text it began in hears of it first, for a click on a link.
            let painter = cx.entity_id();
            cx.defer(move |cx| selection(cx).let_go(painter, cx));
        }
    }

    /// Takes the selection's end to where the held pointer is, going by the last layout.
    pub(super) fn follow_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.filter(|drag| drag.moved) else {
            return;
        };
        let selected = selection(cx);
        let Some(began) = selected.dragged_from(cx.entity_id(), cx) else {
            return;
        };
        match self.reached(drag.at, began, cx) {
            Some((order, reach)) => selected.drag_to(order, reach, &self.whole_text(), cx),
            None => selected.drag_back(drag.at, cx),
        }
    }

    /// The message a point is at and how far into it, or `None` for the one the selection began in.
    /// Beside the list it is the row at that height. What has no letters is selected whole, once the
    /// point is past its middle.
    fn reached(&self, at: Point<Pixels>, began: u64, cx: &mut App) -> Option<(u64, Reach)> {
        let rows = self.place.on_screen();
        let y = (at.y - self.bounds.top()).clamp(px(0.0), self.place.height());
        let row = rows.iter().find(|row| y < row.bottom).or(rows.last())?;
        let ids = self.place.ids();
        let past = |top: Pixels, bottom: Pixels| y >= top + (bottom - top) / 2.0;
        let (order, reach) = match order_of(ids.get(row.index)?) {
            Some(order) => {
                let text = selection(cx).place_of(order, cx);
                let text = text.map(|text| {
                    let top = self.bounds.top();
                    (text.top() - top, text.bottom() - top)
                });
                let reach = match text {
                    Some((top, _)) if y < top && !past(row.top, top) => Reach::Before,
                    Some((_, bottom)) if y >= bottom && past(bottom, row.bottom) => Reach::After,
                    Some(_) => Reach::At(point(at.x, y + self.bounds.top())),
                    None if past(row.top, row.bottom) => Reach::After,
                    None => Reach::Before,
                };
                (order, reach)
            }
            None => {
                // A line between messages goes with the one it is nearer to.
                let above = || {
                    let mut above = ids[..row.index].iter().rev();
                    Some((above.find_map(order_of)?, Reach::After))
                };
                let below = || {
                    let mut below = ids[row.index..].iter();
                    Some((below.find_map(order_of)?, Reach::Before))
                };
                if past(row.top, row.bottom) {
                    below().or_else(above)?
                } else {
                    above().or_else(below)?
                }
            }
        };
        (order != began).then_some((order, reach))
    }

    // ── Scrolling with it ──────────────────────────────────────────────────

    /// How fast the list goes down because of the drag, in pixels a second; up when negative.
    fn drag_speed(&self, cx: &mut App) -> f32 {
        let Some(drag) = self.drag.filter(|drag| drag.moved) else {
            return 0.0;
        };
        let height = f32::from(self.place.height());
        // A list this low has no middle to hold the pointer in.
        if height < 4.0 * EDGE {
            return 0.0;
        }
        let y = f32::from(drag.at.y - self.bounds.top());
        let (over, under) = (EDGE - y, y - (height - EDGE));
        let speed = |past: f32| (past * SPEED).min(MOST_SPEED);
        let speed = if over > 0.0 && self.place.above() > px(0.0) {
            -speed(over)
        } else if under > 0.0 && self.place.below() > px(0.5) {
            speed(under)
        } else {
            return 0.0;
        };
        let holds = selection(cx).dragged_from(self.painter, cx).is_some();
        if holds { speed } else { 0.0 }
    }

    /// Scrolls for the time since the last frame. To be called before the frame's rows are taken.
    pub(super) fn scroll_with_drag(&mut self, window: &Window, cx: &mut Context<Self>) {
        let speed = self.drag_speed(cx);
        let now = self.now;
        let Some(drag) = &mut self.drag else {
            return;
        };
        if speed == 0.0 {
            drag.scrolled = None;
            return;
        }
        if let Some(before) = drag.scrolled.replace(now) {
            let gone = now.saturating_duration_since(before).as_secs_f32();
            self.place.scroll_by(px(speed * gone.min(LONGEST_FRAME)));
        }
        window.request_animation_frame();
    }

    // ── In a frame ─────────────────────────────────────────────────────────

    /// Ends a selection of which an end is no longer among the loaded messages, or reads differently.
    pub(super) fn drop_changed_span(&mut self, cx: &mut Context<Self>) {
        let selected = selection(cx);
        let Some(span) = selected.span_in(cx.entity_id(), cx) else {
            return;
        };
        for (order, _) in [span.first, span.last] {
            let id = MessageId::from(order);
            let text = self.app.read_model(cx, |m| {
                let held = m.chat.messages.window(&self.channel).message(&id)?;
                Some(held.content.clone())
            });
            let Some(text) = text else {
                self.pressed_in = None;
                selected.clear(cx);
                return;
            };
            // How it is drawn changes no letter of it.
            let text = PreparedMarkdown::new(&text, MarkdownOptions::default());
            selected.text_is(order, &text.into(), cx);
        }
    }

    pub(super) fn take_picked(&mut self, cx: &mut Context<Self>) {
        let selected = selection(cx);
        let painter = cx.entity_id();
        if let Some(began) = selected.began_in(painter, cx) {
            self.pressed_in = Some(began.into());
        }
        let index = |(order, end): (u64, SelectedEnd)| {
            let row = RowId::Message(order.into());
            Some((self.place.index_of(&row)?, end))
        };
        self.picked = selected.span_in(painter, cx).and_then(|span| {
            let (first, last) = (index(span.first)?, index(span.last)?);
            Some(Picked { first, last })
        });
        selected.forget_places(painter, cx);
    }

    /// Whether the selection covers something of this message.
    pub(super) fn is_picked(&self, message: &MessageId) -> bool {
        let row = self.place.index_of(&RowId::Message(message.clone()));
        let (Some(picked), Some(row)) = (self.picked, row) else {
            return false;
        };
        (picked.first.0..=picked.last.0).contains(&row)
            && picked.first != (row, SelectedEnd::After)
            && picked.last != (row, SelectedEnd::Before)
    }

    /// The row with a wash over what is selected of it beside its text.
    pub(super) fn washed(
        &self,
        index: usize,
        row: &Row,
        with_files: bool,
        compact: bool,
        drawn: AnyElement,
    ) -> AnyElement {
        let Some(wash) = self.wash_of(index, row, with_files, compact) else {
            return drawn;
        };
        let order = order_of(&row.id);
        let selector = format!("{}-selected", row.id);
        let over = canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let text = order.and_then(|order| selection(cx).place_of(order, cx));
                let part = match (wash, text) {
                    (Wash::Whole, _) => bounds,
                    (_, None) => return,
                    (Wash::OverTheText, Some(text)) => {
                        let height = (text.top() - bounds.top()).max(px(0.0));
                        Bounds::new(bounds.origin, size(bounds.size.width, height))
                    }
                    (Wash::UnderTheText, Some(text)) => Bounds::from_corners(
                        point(bounds.left(), text.bottom().min(bounds.bottom())),
                        bounds.bottom_right(),
                    ),
                };
                let part = Bounds::from_corners(
                    window.pixel_snap_point(part.origin),
                    window.pixel_snap_point(part.bottom_right()),
                );
                window.paint_quad(fill(part, theme::faded(theme::primary(), WASH)));
            },
        );
        div()
            .relative()
            .w_full()
            .child(drawn)
            .child(
                div()
                    .debug_selector(move || selector)
                    .absolute()
                    .inset_0()
                    .child(over.size_full()),
            )
            .into_any_element()
    }

    fn wash_of(&self, index: usize, row: &Row, with_files: bool, compact: bool) -> Option<Wash> {
        let Picked { first, last } = self.picked?;
        if first.0 < index && index < last.0 {
            return Some(Wash::Whole);
        }
        let message = row.message()?;
        if index == first.0 {
            let under = with_files || !message.embeds.is_empty();
            match first.1 {
                SelectedEnd::Before => Some(Wash::Whole),
                SelectedEnd::Within if under => Some(Wash::UnderTheText),
                _ => None,
            }
        } else if index == last.0 {
            let named = message.header == Header::Shown && !compact;
            let poked = matches!(message.body, MessageBody::Poke { .. });
            match last.1 {
                SelectedEnd::After => Some(Wash::Whole),
                SelectedEnd::Within if named || poked || message.reply.is_some() => {
                    Some(Wash::OverTheText)
                }
                _ => None,
            }
        } else {
            None
        }
    }

    // ── Escape ─────────────────────────────────────────────────────────────

    /// Escape ends what is selected here while that has the keyboard, unless there is something on
    /// top of the messages that it closes first.
    pub(super) fn escape_selects_nothing(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bare = event.keystroke.modifiers.number_of_modifiers() == 0;
        if event.keystroke.key != "escape" || !bare {
            return;
        }
        let covered = self.app.read_model(cx, |m| {
            let rings = !m.core.rings.incoming.is_empty() && !m.ui.hide_incoming_overlay;
            let records = m.ui.capturing_key.is_some() || m.ui.capturing_shortcut.is_some();
            let drags = m.ui.tab_drag.is_some();
            m.covers_panes() || m.polls.voters.is_some() || rings || records || drags
        });
        let selected = selection(cx);
        let ours = selected.began_in(cx.entity_id(), cx).is_some();
        if !covered && ours && selected.focus_handle(cx).is_focused(window) {
            self.drag = None;
            selected.clear(cx);
            cx.stop_propagation();
        }
    }

    // ── What is copied ─────────────────────────────────────────────────────

    fn whole_text(&self) -> WholeText {
        let (app, pane, channel) = (self.app.clone(), self.pane, self.channel.clone());
        Rc::new(move |span, ends, cx| text_of(&app, pane, &channel, span, ends, cx))
    }
}

/// The rows of a selection as text.
fn text_of(
    app: &ViewApp,
    pane: PaneId,
    channel: &ChannelId,
    span: &SelectedSpan,
    [first, last]: [String; 2],
    cx: &App,
) -> String {
    app.read_model(cx, |m| {
        let rows = m.rows(pane, channel);
        let index = |order: u64| {
            let id = RowId::Message(order.into());
            rows.iter().position(|row| row.id == id)
        };
        let Some((from, to)) = index(span.first.0).zip(index(span.last.0)) else {
            return String::new();
        };
        let mut out = String::new();
        // Whether what came last is a message, which a blank line parts from what follows.
        let mut after_message = false;
        for (at, row) in rows.iter().enumerate().take(to + 1).skip(from) {
            let (lines, is_message) = match &row.content {
                RowContent::Day(day) => (vec![day.clone()], false),
                RowContent::New => (vec!["New".to_owned()], false),
                RowContent::Message(message) => {
                    let part = if at == from {
                        match span.first.1 {
                            SelectedEnd::Before => Part::All,
                            SelectedEnd::Within => Part::From(&first),
                            SelectedEnd::After => Part::None,
                        }
                    } else if at == to {
                        match span.last.1 {
                            SelectedEnd::Before => Part::None,
                            SelectedEnd::Within => Part::To(&last),
                            SelectedEnd::After => Part::All,
                        }
                    } else {
                        Part::All
                    };
                    (lines_of(m, channel, message, part), true)
                }
                RowContent::Beginning(_) | RowContent::Edge(_) => (Vec::new(), false),
            };
            let mut lines = lines.into_iter().filter(|line| !line.is_empty());
            let Some(line) = lines.next() else {
                continue;
            };
            if !out.is_empty() {
                out.push_str(if after_message { "\n\n" } else { "\n" });
            }
            out.push_str(&line);
            for line in lines {
                out.push('\n');
                out.push_str(&line);
            }
            after_message = is_message;
        }
        out
    })
}

/// How much of a message is copied, with what is selected of its text.
#[derive(Clone, Copy)]
enum Part<'a> {
    None,
    All,
    /// From within its text on.
    From(&'a str),
    /// All before its text and up to there.
    To(&'a str),
}

/// What a message shows, from top to bottom.
fn lines_of(m: &ClientModel, channel: &ChannelId, message: &MessageRow, part: Part) -> Vec<String> {
    let mut lines = Vec::new();
    if matches!(part, Part::None) {
        return lines;
    }
    let name = |id: &ClientId| Some(m.core.directory.clients.get(id)?.name.clone());
    let in_words = |line: &Line| line.with_names(name);
    let edited = message.edited.then(|| "(edited)".to_owned());
    if !matches!(part, Part::From(_)) {
        match message.reply.as_ref().map(|reply| &reply.original) {
            Some(Original::Deleted) => lines.push("Original message was deleted".to_owned()),
            Some(Original::Held { author, line }) => {
                lines.extend([m.name_of(author).to_owned(), in_words(line)]);
            }
            None => {}
        }
        if message.header == Header::Shown {
            lines.extend([m.name_of(&message.author).to_owned(), message.time.clone()]);
            lines.extend(edited.clone());
        }
        match &message.body {
            MessageBody::CallStarted { line, .. }
            | MessageBody::CallEnded { line }
            | MessageBody::Activity { line } => {
                lines.extend([in_words(line), message.time.clone()]);
            }
            MessageBody::Poke { line } => lines.push(in_words(line)),
            MessageBody::Poll { .. } => lines.extend(lines_of_poll(m, channel, message)),
            MessageBody::FileRemoved => lines.push("File removed".to_owned()),
            MessageBody::Unsupported => {
                lines.push("Unable to display this message type".to_owned());
            }
            MessageBody::Text => {}
        }
    }
    let held = m.chat.messages.window(channel).message(&message.id);
    let has_text = matches!(message.body, MessageBody::Text | MessageBody::Poke { .. });
    match (part, held) {
        (Part::From(text) | Part::To(text), _) => lines.push(text.to_owned()),
        (_, Some(held)) if has_text && !held.content.is_empty() => {
            let text = PreparedMarkdown::new(&held.content, MarkdownOptions::default());
            let name = |id: &str| name(&ClientId::parse(id)?).filter(|name| !name.is_empty());
            lines.push(text.plain_text(name));
        }
        _ => {}
    }
    if matches!(part, Part::To(_)) {
        return lines;
    }
    if message.header == Header::Grouped {
        lines.extend(edited);
    }
    for Attachment { filename, size, .. } in held.into_iter().flat_map(shown_attachments) {
        lines.extend([filename.clone(), format_bytes(*size)]);
    }
    for embed in &message.embeds {
        lines.extend(embed.title.iter().chain(&embed.description).cloned());
    }
    lines
}

fn lines_of_poll(m: &ClientModel, channel: &ChannelId, message: &MessageRow) -> Vec<String> {
    let mut lines = vec!["Poll".to_owned()];
    let Some(poll) = &message.poll else {
        return lines;
    };
    if poll.anonymous {
        lines.push("Anonymous".to_owned());
    }
    let left = m.poll_time_left(channel, &message.id, std::time::Instant::now());
    lines.push(left.map_or_else(|| FINAL_RESULTS.to_owned(), |left| left.text));
    lines.extend([poll.question.clone(), poll.hint.clone()]);
    for option in &poll.options {
        lines.push(match &option.emoji {
            Some(emoji) => format!("{emoji} {}", option.text),
            None => option.text.clone(),
        });
        if let Some(added) = &option.added {
            lines.push(added_by_text(added.0.as_ref().map(|id| m.name_of(id))));
        }
        lines.extend([option.count.to_string(), format!("{}%", option.percent)]);
    }
    lines.push(poll.footer.clone());
    lines
}
