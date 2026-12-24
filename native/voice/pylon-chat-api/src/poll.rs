//! Polls: a message that people vote on.

use crate::{ClientId, Snowflake};

/// An option's id, unique in its poll.
pub type AnswerId = Snowflake;

/// A poll as the server has it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Poll {
    /// Goes up by one with every change: of two, the higher is the newer.
    pub generation: u64,
    /// The question.
    pub question: String,
    /// In the order they are shown.
    pub answers: Vec<PollOption>,
    /// More than one option may be voted for.
    pub multi: bool,
    /// Anybody may add an option.
    pub custom: bool,
    /// Nobody can see who voted for what.
    pub anonymous: bool,
    /// How many have voted at all.
    pub voters: u32,
    /// When it closes by itself, in Unix milliseconds of the server's clock. The server marks it
    /// closed up to ten seconds later.
    pub expires_at_ms: u64,
    /// When it was closed. `None`: the server has not closed it.
    pub closed_at_ms: Option<u64>,
    /// What we voted for. `None`: this message did not say, and what was held stays.
    pub mine: Option<Vec<AnswerId>>,
}

/// One option of a poll.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PollOption {
    /// Which option.
    pub id: AnswerId,
    /// Its words.
    pub text: String,
    /// The emoji before them, as Unicode text.
    pub emoji: Option<String>,
    /// Who made it. `None`: an account that was deleted.
    pub by: Option<ClientId>,
    /// Added after the poll was made, by the author or anybody else.
    pub custom: bool,
    /// Its votes.
    pub count: u32,
    /// A few of those who voted for it. Empty on an anonymous poll.
    pub preview: Vec<ClientId>,
}

/// A poll to be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollDraft {
    /// The question.
    pub question: String,
    /// Each option's words, and its emoji.
    pub options: Vec<(String, Option<String>)>,
    /// How long it stays open.
    pub duration_ms: u64,
    /// More than one option may be voted for.
    pub multi: bool,
    /// Anybody may add an option.
    pub custom: bool,
    /// Nobody can see who voted for what. Not with `custom`.
    pub anonymous: bool,
}

/// What `ChatCommand::Poll` asks of one poll. Each is answered by one `ChatEvent::PollDone`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollAsk {
    /// Vote for an option. Where one vote is allowed, it takes the place of ours.
    Vote(AnswerId),
    /// Take our vote back.
    Unvote(AnswerId),
    /// Add an option and vote for it.
    Add { text: String, emoji: Option<String> },
    /// Remove an option that was added. The author's and a moderator's.
    Remove(AnswerId),
    /// Close the poll early. The author's and a moderator's.
    Close,
    /// Those who voted for an option, at most 50 at a time, by id.
    Voters {
        answer: AnswerId,
        /// Those after this one. `None`: from the first.
        after: Option<ClientId>,
    },
}

/// The answer to a `PollAsk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollAnswer {
    /// The poll as it is after what was asked.
    Poll(Poll),
    /// A page of voters. Fewer than 50 are the last.
    Voters(Vec<ClientId>),
}
