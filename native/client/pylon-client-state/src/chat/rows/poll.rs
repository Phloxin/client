//! A poll's card.

use pylon_chat_api::{AnswerId, ClientId, Poll};

use super::RowContext;
use crate::polls::model::{my_votes, poll_percent, poll_winners};
use crate::polls::text::{poll_footer, poll_hint, results_label};

/// The most voters' pictures on an option.
pub const POLL_PICTURES_MAX: usize = 5;

/// Everything a poll's card draws but the time left, which changes by itself, and what we may do
/// with it: `ClientModel` answers both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollRow {
    pub question: String,
    /// The line under the question.
    pub hint: String,
    /// The last line.
    pub footer: String,
    pub closed: bool,
    /// Several options may be picked: square markers.
    pub multi: bool,
    pub anonymous: bool,
    /// People may add options, while it is open.
    pub custom: bool,
    /// Several options have won.
    pub tie: bool,
    pub options: Vec<PollOptionRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollOptionRow {
    pub id: AnswerId,
    pub text: String,
    pub emoji: Option<String>,
    /// It was added after the poll was made.
    pub added: Option<AddedBy>,
    pub count: u32,
    /// Also how far the fill behind the option goes.
    pub percent: u8,
    /// We voted for it, or just asked to: the counts wait for the server.
    pub mine: bool,
    pub winner: bool,
    /// Whose pictures are drawn. Empty on an anonymous poll.
    pub pictures: Vec<ClientId>,
    /// Who voted for it can be asked for.
    pub listable: bool,
    /// The count, the share and the place in words.
    pub label: String,
}

/// Who added an option. `None`: their account is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedBy(pub Option<ClientId>);

impl PollRow {
    pub(super) fn new(poll: &Poll, context: &RowContext) -> Self {
        let closed = poll.closed_at_ms.is_some();
        let winners = poll_winners(poll, closed);
        let tie = winners.len() > 1;
        let mine = my_votes(poll);
        let options = poll.answers.iter().map(|answer| {
            let percent = poll_percent(answer.count, poll.voters);
            let winner = winners.iter().any(|won| won.id == answer.id);
            let listable = !poll.anonymous && answer.count > 0;
            PollOptionRow {
                id: answer.id.clone(),
                text: answer.text.clone(),
                emoji: answer.emoji.clone(),
                added: answer.custom.then(|| AddedBy(answer.by.clone())),
                count: answer.count,
                percent,
                mine: mine.contains(&&answer.id),
                winner,
                pictures: if listable {
                    let shown = answer.preview.iter().take(POLL_PICTURES_MAX);
                    shown.cloned().collect()
                } else {
                    Vec::new()
                },
                listable,
                label: results_label(answer.count, percent, winner, tie, listable),
            }
        });
        Self {
            question: poll.question.clone(),
            hint: poll_hint(poll, closed, &winners),
            footer: poll_footer(poll, closed, context.now_ms, context.zone, context.hours),
            closed,
            multi: poll.multi,
            anonymous: poll.anonymous,
            custom: poll.custom,
            tie,
            options: options.collect(),
        }
    }
}
