mod draft;
mod model;
mod text;
mod time;

use pylon_chat_api::{Poll, PollOption, Snowflake};

/// An option without votes.
pub fn option(id: u64, text: &str, count: u32) -> PollOption {
    PollOption {
        id: Snowflake::from(id),
        text: text.to_owned(),
        emoji: None,
        by: Some(Snowflake::from(7)),
        custom: false,
        count,
        preview: Vec::new(),
    }
}

/// A poll with the options 10 and 11, of which nobody said what we voted for.
pub fn poll(generation: u64) -> Poll {
    Poll {
        generation,
        question: "Lunch?".to_owned(),
        answers: vec![option(10, "Option 10", 0), option(11, "Option 11", 0)],
        multi: false,
        custom: false,
        anonymous: false,
        voters: 0,
        expires_at_ms: 100_000,
        closed_at_ms: None,
        mine: None,
    }
}

pub fn ids(ids: &[u64]) -> Vec<Snowflake> {
    ids.iter().copied().map(Snowflake::from).collect()
}
