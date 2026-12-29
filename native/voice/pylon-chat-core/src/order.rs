//! The order of what is sent, where two requests that cross would leave the wrong thing behind.
//!
//! Texts to one channel go out one at a time, each when the one before it was answered, so that two
//! typed quickly cannot swap (`Lines`). A message with files takes no part: it waits for none and
//! none waits for it. The same goes for the edits of one message, for the toggles of one reaction and
//! for how far one channel is read (`Turns`).

use std::{
    collections::{HashMap, VecDeque},
    hash::Hash,
};

use pylon_chat_api::ChannelId;

use crate::{
    send::Outgoing,
    session::{Post, Posted},
};

/// A channel with a text out.
struct Line {
    out: u64,
    waiting: VecDeque<Outgoing>,
}

#[derive(Default)]
pub(crate) struct Lines(HashMap<ChannelId, Line>);

impl Lines {
    /// Gives the text back to be sent now, or keeps it until its turn.
    pub fn join(&mut self, text: Outgoing) -> Option<Outgoing> {
        match self.0.get_mut(&text.channel) {
            Some(line) => {
                line.waiting.push_back(text);
                None
            }
            None => {
                let line = Line {
                    out: text.req_id,
                    waiting: VecDeque::new(),
                };
                self.0.insert(text.channel.clone(), line);
                Some(text)
            }
        }
    }

    /// `req_id` is done with. When it was the one out, gives the next to send.
    pub fn over(&mut self, channel: &ChannelId, req_id: u64) -> Option<Outgoing> {
        let line = self.0.get_mut(channel)?;
        if line.out != req_id {
            return None;
        }
        let next = line.waiting.pop_front();
        match &next {
            Some(next) => line.out = next.req_id,
            None => {
                self.0.remove(channel);
            }
        }
        next
    }

    /// Takes `req_id` out, whether it waits or is out. When it was out, gives the next to send.
    pub fn cancel(&mut self, req_id: u64) -> Option<Outgoing> {
        let out = self.0.iter().find(|(_, line)| line.out == req_id);
        if let Some(channel) = out.map(|(channel, _)| channel.clone()) {
            return self.over(&channel, req_id);
        }
        for line in self.0.values_mut() {
            line.waiting.retain(|text| text.req_id != req_id);
        }
        None
    }
}

/// One request out at a time for each key, and what waits for it. A key that is here has one out.
pub(crate) struct Turns<K, T>(HashMap<K, VecDeque<T>>);

impl<K, T> Default for Turns<K, T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: Clone + Eq + Hash, T> Turns<K, T> {
    /// Gives `next` back to be sent now, or keeps it until its turn.
    pub fn join(&mut self, key: &K, next: T) -> Option<T> {
        match self.0.get_mut(key) {
            Some(waiting) => {
                waiting.push_back(next);
                None
            }
            None => {
                self.0.insert(key.clone(), VecDeque::new());
                Some(next)
            }
        }
    }

    /// `join` where only the newest matters: it takes the place of whatever waits.
    pub fn replace(&mut self, key: &K, next: T) -> Option<T> {
        if let Some(waiting) = self.0.get_mut(key) {
            waiting.clear();
        }
        self.join(key, next)
    }

    /// Whether anything waits for the one out.
    pub fn any_waits(&self, key: &K) -> bool {
        self.0.get(key).is_some_and(|waiting| !waiting.is_empty())
    }

    /// The one out is done with. Gives the next to send.
    pub fn over(&mut self, key: &K) -> Option<T> {
        let next = self.0.get_mut(key)?.pop_front();
        if next.is_none() {
            self.0.remove(key);
        }
        next
    }
}

/// Held by the task that sends what others wait for: however the task ends, its turn is over.
pub(crate) struct Turn {
    post: Post,
    over: Option<Posted>,
}

impl Turn {
    /// `over` is posted when this is dropped.
    pub fn new(post: Post, over: Posted) -> Self {
        Self {
            post,
            over: Some(over),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(over) = self.over.take() {
            self.post.post(over);
        }
    }
}
