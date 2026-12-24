//! A channel's history, a page at a time.

use std::collections::hash_map::Entry;

use pylon_chat_api::{ChannelId, ChatEvent, Message, MessageId, RequestError};
use reqwest::Method;

use crate::{
    request,
    session::{Posted, Session},
    wire::WireMessage,
};

/// The most the server gives at once. A page with fewer reaches the end of what there is.
const PAGE: usize = 50;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum Cursor {
    Latest,
    Before(MessageId),
    After(MessageId),
    Around(MessageId),
}

/// Which page was asked for.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct PageKey {
    channel: ChannelId,
    cursor: Cursor,
}

pub(crate) type PageResult = Result<Vec<Message>, RequestError>;

impl PageKey {
    fn path(&self) -> String {
        let from = match &self.cursor {
            Cursor::Latest => String::new(),
            Cursor::Before(id) => format!("&before={id}"),
            Cursor::After(id) => format!("&after={id}"),
            Cursor::Around(id) => format!("&around={id}"),
        };
        format!("/channels/{}/messages?limit={PAGE}{from}", self.channel)
    }

    fn event(&self, req_id: u64, result: PageResult) -> ChatEvent {
        let channel = self.channel.clone();
        let end = result.map(|messages| {
            let end = messages.len() < PAGE;
            (messages, end)
        });
        match &self.cursor {
            Cursor::Latest => ChatEvent::LatestPage {
                req_id,
                channel,
                result: end,
            },
            Cursor::Before(before) => ChatEvent::OlderPage {
                req_id,
                channel,
                before: before.clone(),
                result: end,
            },
            Cursor::After(after) => ChatEvent::NewerPage {
                req_id,
                channel,
                after: after.clone(),
                result: end,
            },
            // Which side ran out is not told, so only a page that is not full says anything.
            Cursor::Around(around) => ChatEvent::AroundPage {
                req_id,
                channel,
                around: around.clone(),
                result: end.map(|(messages, end)| (messages, end, end)),
            },
        }
    }
}

impl Session {
    /// The newest page goes to the server every time: an answer on its way may be older than the
    /// asking. The others are asked once, and everybody who asked meanwhile gets the answer.
    pub fn load(&mut self, req_id: u64, channel: ChannelId, cursor: Cursor) {
        let key = PageKey { channel, cursor };
        let shared = key.cursor != Cursor::Latest;
        if shared {
            match self.pages.entry(key.clone()) {
                Entry::Occupied(mut asked) => return asked.get_mut().push(req_id),
                Entry::Vacant(free) => {
                    free.insert(vec![req_id]);
                }
            }
        }
        let (account, post) = (self.account.clone(), self.post.clone());
        self.spawn(async move {
            let page =
                request::json::<Vec<WireMessage>>(&account, Method::GET, &key.path(), None).await;
            let result = page.map(|page| {
                let base = account.api_base();
                page.into_iter()
                    .map(|message| message.into_message(base))
                    .collect()
            });
            if shared {
                post.post(Posted::Page { key, result });
            } else {
                post.event(key.event(req_id, result));
            }
        });
    }

    /// The one answer of a shared page, once for each who asked for it.
    pub fn page_answered(&mut self, key: PageKey, result: PageResult) -> Vec<ChatEvent> {
        let asked = self.pages.remove(&key).unwrap_or_default();
        asked
            .into_iter()
            .map(|req_id| key.event(req_id, result.clone()))
            .collect()
    }
}
