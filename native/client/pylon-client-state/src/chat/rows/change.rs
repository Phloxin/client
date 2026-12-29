//! What a panel's list was last given, and what is different now.

use std::collections::{BTreeMap, HashMap};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use pylon_chat_api::{ChannelId, ClientId, MessageId};

use super::build::{Row, RowId, build_rows_with};
use super::line::OriginalLines;
use super::time::{HourFormat, local};
use super::{ChannelHead, RowContext};
use crate::chat::messages::{ChatMessages, PanelId};

/// `removed` rows at `start` gave way to `inserted` others. `start` counts in the list as the
/// splices before this one left it, which is also where the new rows are in the new list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Splice {
    pub start: usize,
    pub removed: usize,
    pub inserted: usize,
}

/// A row that stayed and is not what it was. `index` is its place in the new list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub index: usize,
    pub id: RowId,
}

/// The splices in the order they are to be made, top to bottom, and then the rows to draw anew.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Edit {
    pub splices: Vec<Splice>,
    pub changed: Vec<Changed>,
}

impl Edit {
    pub fn is_empty(&self) -> bool {
        self.splices.is_empty() && self.changed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowsChange {
    /// The first list, or one from elsewhere in the history: no measured height and no place in
    /// the old one means anything.
    Reset,
    /// Empty when nothing changed.
    Edit(Edit),
}

/// What makes `new` out of `old`. Both are lists of one channel, without a row twice.
pub fn diff_rows(old: &[Row], new: &[Row]) -> Edit {
    let mut edit = Edit::default();
    // Matched up to here, in each list.
    let (mut from_old, mut from_new) = (0, 0);
    let mut keep = |i: usize, j: usize| {
        if i > from_old || j > from_new {
            edit.splices.push(Splice {
                start: from_new,
                removed: i - from_old,
                inserted: j - from_new,
            });
        }
        if let (Some(was), Some(is)) = (old.get(i), new.get(j))
            && was != is
        {
            edit.changed.push(Changed {
                index: j,
                id: is.id.clone(),
            });
        }
        (from_old, from_new) = (i + 1, j + 1);
    };

    let same = |(a, b): &(&Row, &Row)| a.id == b.id;
    let head = old.iter().zip(new).take_while(same).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(same)
        .count();
    let (old_end, new_end) = (old.len() - tail, new.len() - tail);
    for i in 0..head {
        keep(i, i);
    }

    // Messages never change places among themselves, so those in both lists hold it together. The
    // rows between two of them are matched only with those between the same two: a line that moved
    // past a message is taken out and put in, and the message stays.
    let messages: HashMap<&MessageId, usize> = old[head..old_end]
        .iter()
        .enumerate()
        .filter_map(|(i, row)| Some((message_id(row)?, head + i)))
        .collect();
    let (mut gap_old, mut gap_new) = (head, head);
    for j in head..=new_end {
        let i = if j == new_end {
            Some(old_end)
        } else {
            message_id(&new[j])
                .and_then(|id| messages.get(id).copied())
                .filter(|i| *i >= gap_old)
        };
        let Some(i) = i else { continue };
        let mut next = gap_old;
        for (between, row) in new.iter().enumerate().take(j).skip(gap_new) {
            // A message in both lists ends the gap, so one inside it is new.
            if message_id(row).is_some() {
                continue;
            }
            let found = old[next..i].iter().position(|r| r.id == row.id);
            if let Some(found) = found {
                keep(next + found, between);
                next += found + 1;
            }
        }
        if j < new_end {
            keep(i, j);
        }
        (gap_old, gap_new) = (i + 1, j + 1);
    }

    for k in 0..tail {
        keep(old_end + k, new_end + k);
    }
    // The end of both lists, which holds no row.
    keep(old.len(), new.len());
    edit
}

fn message_id(row: &Row) -> Option<&MessageId> {
    match &row.id {
        RowId::Message(id) => Some(id),
        _ => None,
    }
}

/// Everything a list was made from. Equal: the list would be the same.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    revision: u64,
    /// The rows' ends and number. A channel that was dropped and came back counts its revisions
    /// from the start again.
    ends: Option<(MessageId, MessageId, usize)>,
    first_unread: Option<MessageId>,
    me: Option<ClientId>,
    today: Option<Date>,
    zone: TimeZone,
    hours: HourFormat,
    compact: bool,
    name: String,
    icon: Option<String>,
    direct: bool,
}

impl Source {
    fn of(messages: &ChatMessages, channel: &ChannelId, context: &RowContext) -> Self {
        let window = messages.window(channel);
        let ChannelHead { name, icon, direct } = context.channel;
        Self {
            revision: window.revision(),
            ends: window
                .oldest_id()
                .cloned()
                .zip(window.newest_id().cloned())
                .map(|(oldest, newest)| (oldest, newest, window.rows().len())),
            first_unread: messages.divider(channel).and_then(|d| d.first),
            me: messages.me().cloned(),
            today: local(context.now_ms, context.zone).map(|now| now.date()),
            zone: context.zone.clone(),
            hours: context.hours,
            compact: context.compact,
            name: name.to_owned(),
            icon: icon.map(str::to_owned),
            direct,
        }
    }
}

#[derive(Debug, Clone)]
struct Given {
    source: Source,
    swaps: u64,
    rows: Vec<Row>,
    lines: OriginalLines,
}

/// The list last given for each chat of each panel. Two panels can show one chat, and each has
/// its own list to keep up.
#[derive(Debug, Clone, Default)]
pub struct ChatRows {
    given: BTreeMap<(PanelId, ChannelId), Given>,
}

impl ChatRows {
    pub fn new() -> Self {
        Self::default()
    }

    /// Brings a panel's list of a chat up to date and says what changed since the last call for
    /// the two. The change is told once: whoever calls this must apply it.
    pub fn update(
        &mut self,
        messages: &ChatMessages,
        panel: PanelId,
        channel: &ChannelId,
        context: &RowContext,
    ) -> RowsChange {
        let source = Source::of(messages, channel, context);
        let swaps = messages.window(channel).swaps();
        let key = (panel, channel.clone());
        if let Some(given) = self.given.get_mut(&key)
            && given.swaps == swaps
        {
            if given.source == source {
                return RowsChange::Edit(Edit::default());
            }
            let rows = build_rows_with(messages, channel, context, &mut given.lines);
            given.lines.keep_answered(&rows);
            let edit = diff_rows(&given.rows, &rows);
            given.rows = rows;
            given.source = source;
            return RowsChange::Edit(edit);
        }
        let mut lines = OriginalLines::default();
        let rows = build_rows_with(messages, channel, context, &mut lines);
        self.given.insert(
            key,
            Given {
                source,
                swaps,
                rows,
                lines,
            },
        );
        RowsChange::Reset
    }

    /// The list as of the last [`ChatRows::update`]; empty before the first.
    pub fn rows(&self, panel: PanelId, channel: &ChannelId) -> &[Row] {
        self.given
            .get(&(panel, channel.clone()))
            .map_or(&[], |given| &given.rows)
    }

    /// Where a row is in the list, to scroll to it.
    pub fn index_of(&self, panel: PanelId, channel: &ChannelId, id: &RowId) -> Option<usize> {
        self.rows(panel, channel).iter().position(|r| &r.id == id)
    }

    /// The panel closed.
    pub fn forget_panel(&mut self, panel: PanelId) {
        self.given.retain(|(p, _), _| *p != panel);
    }

    /// The panel shows another chat now.
    pub fn forget_list(&mut self, panel: PanelId, channel: &ChannelId) {
        self.given.remove(&(panel, channel.clone()));
    }

    /// The channel is gone.
    pub fn forget_channel(&mut self, channel: &ChannelId) {
        self.given.retain(|(_, c), _| c != channel);
    }
}
