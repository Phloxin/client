//! Polls: what the server writes of one, and what is asked of it.

use pylon_chat_api::{
    ChannelId, ChatEvent, ClientId, MessageId, Poll, PollAnswer, PollAsk, PollOption, Snowflake,
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    order::Turn,
    session::{Posted, Session},
    wire::{WireEmoji, WireUserIds, null_as_default},
};

/// How many voters are asked for at once.
const VOTERS: usize = 50;

/// One poll: the channel and the message.
pub(crate) type PollKey = (ChannelId, MessageId);

#[derive(Deserialize)]
pub(crate) struct WirePoll {
    generation: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    question: String,
    #[serde(default, deserialize_with = "null_as_default")]
    answers: Vec<WireOption>,
    #[serde(default)]
    allow_multi_answer: bool,
    #[serde(default)]
    allow_custom_answers: bool,
    #[serde(default)]
    anonymous: bool,
    #[serde(default)]
    total_voters: u32,
    expires_at: u64,
    #[serde(default)]
    closed_at: Option<u64>,
    /// Left out of what goes to everybody.
    #[serde(default)]
    my_answer_ids: Option<Vec<Snowflake>>,
}

#[derive(Deserialize)]
struct WireOption {
    id: Snowflake,
    #[serde(default, deserialize_with = "null_as_default")]
    text: String,
    #[serde(default)]
    emoji: Option<WireEmoji>,
    #[serde(default)]
    created_by: Option<ClientId>,
    #[serde(default)]
    is_custom: bool,
    #[serde(default)]
    count: u32,
    #[serde(default, deserialize_with = "null_as_default")]
    voter_preview_ids: Vec<ClientId>,
}

impl WirePoll {
    pub fn into_poll(self) -> Poll {
        let option = |option: WireOption| PollOption {
            id: option.id,
            text: option.text,
            emoji: match option.emoji {
                Some(WireEmoji::Basic { value }) => Some(value),
                Some(WireEmoji::Other) | None => None,
            },
            by: option.created_by,
            custom: option.is_custom,
            count: option.count,
            preview: option.voter_preview_ids,
        };
        Poll {
            generation: self.generation,
            question: self.question,
            answers: self.answers.into_iter().map(option).collect(),
            multi: self.allow_multi_answer,
            custom: self.allow_custom_answers,
            anonymous: self.anonymous,
            voters: self.total_voters,
            expires_at_ms: self.expires_at,
            closed_at_ms: self.closed_at,
            mine: self.my_answer_ids,
        }
    }
}

/// A message's `interactable`, when it is a poll that reads.
pub(crate) fn read_interactable(value: &Value) -> Option<Poll> {
    (value["type"] == "poll")
        .then(|| WirePoll::deserialize(value).ok())
        .flatten()
        .map(WirePoll::into_poll)
}

impl Session {
    /// What changes a poll goes out one request at a time, so that a vote and the taking back of it
    /// cannot swap. A look at who voted changes nothing and waits for none.
    pub fn poll(&mut self, req_id: u64, channel: ChannelId, message: MessageId, ask: PollAsk) {
        if let PollAsk::Voters { answer, after } = ask {
            let mut path = format!(
                "/channels/{channel}/messages/{message}/poll/answers/{answer}/voters?limit={VOTERS}"
            );
            if let Some(after) = after {
                path += &format!("&after={after}");
            }
            self.ask(
                Method::GET,
                path,
                None,
                move |result: Result<WireUserIds, _>| {
                    [ChatEvent::PollDone {
                        req_id,
                        channel,
                        message,
                        result: result.map(|users| PollAnswer::Voters(users.user_ids)),
                    }]
                },
            );
            return;
        }
        let key = (channel, message);
        if let Some((req_id, ask)) = self.polls.join(&key, (req_id, ask)) {
            self.send_poll_ask(key, req_id, ask);
        }
    }

    pub fn poll_answered(&mut self, key: PollKey) {
        if let Some((req_id, ask)) = self.polls.over(&key) {
            self.send_poll_ask(key, req_id, ask);
        }
    }

    fn send_poll_ask(&mut self, key: PollKey, req_id: u64, ask: PollAsk) {
        let turn = Turn::new(self.post.clone(), Posted::PollOver(key.clone()));
        let (channel, message) = key;
        let poll = format!("/channels/{channel}/messages/{message}/poll");
        let (method, path, body) = match ask {
            PollAsk::Vote(answer) => (Method::PUT, format!("{poll}/answers/{answer}/vote"), None),
            PollAsk::Unvote(answer) => (
                Method::DELETE,
                format!("{poll}/answers/{answer}/vote"),
                None,
            ),
            PollAsk::Add { text, emoji } => {
                let mut body = json!({ "text": text });
                if let Some(emoji) = emoji {
                    body["emoji"] = emoji.into();
                }
                (Method::POST, format!("{poll}/answers"), Some(body))
            }
            PollAsk::Remove(answer) => (Method::DELETE, format!("{poll}/answers/{answer}"), None),
            PollAsk::Close => (Method::POST, format!("{poll}/close"), None),
            PollAsk::Voters { .. } => return,
        };
        self.ask(method, path, body, move |result: Result<WirePoll, _>| {
            drop(turn);
            [ChatEvent::PollDone {
                req_id,
                channel,
                message,
                result: result.map(|poll| PollAnswer::Poll(poll.into_poll())),
            }]
        });
    }
}
