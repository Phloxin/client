//! A poll and how newer news of it folds into it.
//!
//! The server sends a poll whole on every change, with a `generation` that goes up by one. Those
//! come in any order, so each poll keeps two marks: the generation of what everybody sees, and
//! that of our own votes, which only some of what comes names. Each part is taken only from
//! something newer than what is held, so that nothing late rolls a card back.

use pylon_chat_api::{AnswerId, Poll, PollOption};

/// A poll as far as it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PollState {
    /// Its `mine` is what we voted for as of `votes_of`, and never `None`.
    poll: Poll,
    /// The generation our own votes are of. `None`: nothing said yet.
    votes_of: Option<u64>,
}

impl PollState {
    pub fn new(mut poll: Poll) -> Self {
        let votes_of = poll.mine.is_some().then_some(poll.generation);
        poll.mine.get_or_insert_default();
        let mut state = Self { poll, votes_of };
        state.settle();
        state
    }

    pub fn poll(&self) -> &Poll {
        &self.poll
    }

    /// The poll as it is shown: `mine` is `None` while nobody said what we voted for.
    pub fn shown(&self) -> Poll {
        let mut poll = self.poll.clone();
        if self.votes_of.is_none() {
            poll.mine = None;
        }
        poll
    }

    /// Our votes on options that are gone go with them. Votes newer than the options may name one
    /// that is not known yet, and wait for it.
    fn settle(&mut self) {
        if self
            .votes_of
            .is_some_and(|votes| votes > self.poll.generation)
        {
            return;
        }
        let Poll { answers, mine, .. } = &mut self.poll;
        if let Some(mine) = mine {
            mine.retain(|id| answers.iter().any(|answer| &answer.id == id));
        }
    }

    /// Takes whatever of `incoming` is newer. `false`: nothing was.
    pub fn merge(&mut self, mut incoming: Poll) -> bool {
        let votes = incoming.mine.take();
        let generation = incoming.generation;
        let shared = generation > self.poll.generation;
        let viewer = votes.is_some() && Some(generation) > self.votes_of;
        if shared {
            incoming.mine = self.poll.mine.take();
            self.poll = incoming;
        }
        if viewer {
            self.poll.mine = votes;
            self.votes_of = Some(generation);
        }
        if shared || viewer {
            self.settle();
        }
        shared || viewer
    }

    /// Our own votes as of `generation`, from any of our devices.
    pub fn voted(&mut self, generation: u64, answers: Vec<AnswerId>) -> bool {
        let newer = Some(generation) > self.votes_of;
        if newer {
            self.poll.mine = Some(answers);
            self.votes_of = Some(generation);
            self.settle();
        }
        newer
    }

    /// The poll is closed though the server's own closing is not here yet: it refused a change for
    /// that, or the time is over. Its closing is newer and says when. `false`: it was closed.
    pub fn close(&mut self, server_now_ms: u64) -> bool {
        let open = self.poll.closed_at_ms.is_none();
        if open {
            self.poll.closed_at_ms = Some(server_now_ms.min(self.poll.expires_at_ms));
        }
        open
    }

    /// The server has no such option any more. No option gets its id again, so it goes now.
    pub fn drop_answer(&mut self, answer: &AnswerId) -> bool {
        let before = self.poll.answers.len();
        self.poll.answers.retain(|a| &a.id != answer);
        if let Some(mine) = &mut self.poll.mine {
            mine.retain(|id| id != answer);
        }
        before != self.poll.answers.len()
    }
}

/// Closed by somebody, or past its time by the server's clock: the server closes it some seconds
/// later.
pub fn is_poll_closed(poll: &Poll, server_now_ms: u64) -> bool {
    poll.closed_at_ms.is_some() || server_now_ms >= poll.expires_at_ms
}

/// What we voted for, of the options the poll has.
pub fn my_votes(poll: &Poll) -> Vec<&AnswerId> {
    let mine = poll.mine.as_deref().unwrap_or_default();
    let known = |id: &&AnswerId| poll.answers.iter().any(|answer| &answer.id == *id);
    mine.iter().filter(known).collect()
}

/// How many of those who voted picked an option, in percent. Where several may be picked they add
/// up to more than 100.
pub fn poll_percent(count: u32, voters: u32) -> u8 {
    if voters == 0 {
        return 0;
    }
    let (count, voters) = (u64::from(count), u64::from(voters));
    let percent = (200 * count + voters) / (2 * voters);
    u8::try_from(percent.min(100)).unwrap_or(100)
}

/// The options with the most votes once the poll is closed: every tied one, none without votes.
pub fn poll_winners(poll: &Poll, closed: bool) -> Vec<&PollOption> {
    let most = poll.answers.iter().map(|a| a.count).max().unwrap_or(0);
    if !closed || most == 0 {
        return Vec::new();
    }
    poll.answers.iter().filter(|a| a.count == most).collect()
}

/// Whether one more option may be added from the card.
pub fn can_add_option(poll: &Poll, closed: bool, max_answers: usize) -> bool {
    poll.custom && !closed && poll.answers.len() < max_answers
}
