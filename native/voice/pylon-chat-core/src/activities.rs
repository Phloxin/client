//! The activity rooms' requests, whose answers go to whoever asked and not to the interface's events.

use pylon_activities_api::{
    ActivityCatalogItem, ActivityRest, ChannelId, OpenRoomResponse, RestError, RestFuture, RoomId,
    RoomTicket,
    youtube::{described_from, is_video_id, oembed_url},
};
use pylon_chat_api::{Described, Epoch, RequestError, VideoLookup};
use reqwest::Method;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};
use tokio::sync::{
    mpsc::WeakUnboundedSender,
    oneshot::{self, Receiver},
};

use crate::{
    Input,
    request::{self, encoded},
    session::Session,
};

/// Something to be done on the session it was asked of. Dropped when that is not live.
pub(crate) type SessionAsk = Box<dyn FnOnce(&mut Session) + Send>;

/// The requests of one session. It holds the core up no longer than the handle it came from does.
pub(crate) struct Activities {
    pub epoch: Epoch,
    pub inputs: WeakUnboundedSender<Input>,
}

impl Activities {
    /// Runs what `work` makes of the session on a task of the session's. The answer never comes
    /// when the session is not live or ends first.
    fn on_session<T, F>(&self, work: impl FnOnce(&Session) -> F + Send + 'static) -> Receiver<T>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let (reply, answer) = oneshot::channel();
        let ask: SessionAsk = Box::new(move |session| {
            let work = work(session);
            session.spawn(async move {
                let _ = reply.send(work.await);
            });
        });
        if let Some(inputs) = self.inputs.upgrade() {
            let _ = inputs.send(Input::Ask(self.epoch, ask));
        }
        answer
    }

    fn ask<T>(&self, method: Method, path: String, body: Option<Value>) -> RestFuture<T>
    where
        T: DeserializeOwned + Send + 'static,
    {
        let answer = self.on_session(|session| {
            let account = session.account.clone();
            async move { request::json(&account, method, &path, body).await }
        });
        Box::pin(async move {
            answer
                .await
                .unwrap_or_else(|_| Err(RequestError::Local("the session is over".into())))
                .map_err(rest_error)
        })
    }

    /// Asks for something of one room, by the rest of the path after its id.
    fn ask_of_room<T>(&self, method: Method, room_id: &RoomId, rest: &str) -> RestFuture<T>
    where
        T: DeserializeOwned + Send + 'static,
    {
        let id = room_id.as_str();
        // Escaping leaves the dots as they are, and a server may take an escaped slash for a real
        // one: the request would go to another path.
        if matches!(id, "" | "." | "..") || id.contains('/') {
            let refused =
                RequestError::Local("the room's id is not one a request can be made for".into());
            return Box::pin(async { Err(rest_error(refused)) });
        }
        let path = format!("/activities/rooms/{}{rest}", encoded(id));
        self.ask(method, path, None)
    }

    pub fn describe(&self, video_id: &str) -> VideoLookup {
        // It goes into the address as it is.
        if !is_video_id(video_id) {
            return Box::pin(async {
                Described {
                    title: None,
                    playable: false,
                }
            });
        }
        let url = oembed_url(video_id);
        let answer = self.on_session(|session| {
            let foreign = session.foreign.clone();
            async move { foreign.describe(&url).await }
        });
        Box::pin(async move { answer.await.unwrap_or_else(|_| described_from(None, None)) })
    }
}

impl ActivityRest for Activities {
    fn list_activities(&self) -> RestFuture<Vec<ActivityCatalogItem>> {
        self.ask(Method::GET, "/activities".into(), None)
    }

    fn open_room(&self, channel_id: &ChannelId, activity_id: &str) -> RestFuture<OpenRoomResponse> {
        let path = format!("/channels/{channel_id}/activities");
        let body = json!({ "activity_id": activity_id });
        self.ask(Method::POST, path, Some(body))
    }

    fn room_ticket(&self, room_id: &RoomId) -> RestFuture<RoomTicket> {
        self.ask_of_room(Method::POST, room_id, "/ticket")
    }

    fn end_room(&self, room_id: &RoomId) -> RestFuture<()> {
        let answer = self.ask_of_room::<IgnoredAny>(Method::DELETE, room_id, "");
        Box::pin(async move { answer.await.map(drop) })
    }
}

fn rest_error(error: RequestError) -> RestError {
    match error {
        RequestError::Refused {
            status,
            code,
            message,
        } => RestError {
            code: Some(code).filter(|code| !code.is_empty()),
            status: Some(status),
            message,
        },
        RequestError::NoAnswer(message) | RequestError::Local(message) => RestError {
            code: None,
            status: None,
            message,
        },
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    #[tokio::test]
    async fn a_video_with_a_malformed_id_is_not_playable_and_nothing_is_asked_of_the_session() {
        let (tx, mut inputs) = unbounded_channel();
        let activities = Activities {
            epoch: 1,
            inputs: tx.downgrade(),
        };
        for bad in ["", "../../../x&a=b", "M7lc1UVf-VEx", "M7lc1UVf VE"] {
            let answer = activities.describe(bad);
            // Before the answer is waited for: nobody here would ever give one.
            assert!(inputs.try_recv().is_err(), "asked about {bad:?}");
            let refused = Described {
                title: None,
                playable: false,
            };
            assert_eq!(answer.await, refused, "{bad:?}");
        }
        // The session would be asked about a proper one. It is not run, so nothing goes out.
        let _answer = activities.describe("M7lc1UVf-VE");
        assert!(matches!(inputs.try_recv(), Ok(Input::Ask(1, _))));
    }
}
