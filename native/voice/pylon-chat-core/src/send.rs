//! Sending a message, with its files.

use std::{
    io,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use pylon_call_core::{AccountSession, BodyFactory};
use pylon_chat_api::{ChannelId, ChatEvent, MessageId, PendingUpload, PollDraft, RequestError};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::AbortHandle;

use crate::{
    multipart::{Body, Watch},
    pace::Pace,
    request::{accepted, failed, no_answer, read_json},
    session::Post,
};

pub(crate) struct Outgoing {
    pub req_id: u64,
    pub channel: ChannelId,
    pub content: String,
    pub reply_to: Option<MessageId>,
    pub attachments: Vec<PendingUpload>,
    /// The message is a poll; `content` then follows it as one of its own.
    pub poll: Option<PollDraft>,
}

pub(crate) struct SendControl {
    pub gate: Arc<Gate>,
    pub task: AbortHandle,
}

impl SendControl {
    /// Stops the request, unless its last bytes are on their way: then the server may have the
    /// message by the time the connection closes, and it goes on to learn whether it does.
    pub fn cancel(self) {
        let mut state = self.gate.state();
        state.cancelled = true;
        if !state.whole {
            self.task.abort();
        }
    }
}

/// Decides between a cancellation and the last bytes of a body: whichever comes first.
#[derive(Default)]
pub(crate) struct Gate(Mutex<GateState>);

#[derive(Default)]
struct GateState {
    cancelled: bool,
    /// All of the body was handed on.
    whole: bool,
}

impl Gate {
    fn state(&self) -> MutexGuard<'_, GateState> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// Lets the body through the gate and tells how far it is.
struct Outlet {
    gate: Arc<Gate>,
    /// `None` for a message without files, which is out at once.
    progress: Option<(u64, Post)>,
    pace: Mutex<Pace>,
    /// Why the body ended early.
    failure: Mutex<Option<String>>,
}

impl Watch for Outlet {
    fn next(&self, sent: u64, total: u64) -> io::Result<()> {
        {
            let mut state = self.gate.state();
            if state.cancelled {
                return Err(io::Error::other("cancelled"));
            }
            state.whole = sent == total;
        }
        if let Some((req_id, post)) = &self.progress {
            let mut pace = self.pace.lock().unwrap_or_else(|error| error.into_inner());
            if pace.tell(sent, sent == total) {
                post.event(ChatEvent::UploadProgress {
                    req_id: *req_id,
                    sent,
                    total,
                });
            }
        }
        Ok(())
    }

    fn failed(&self, why: &io::Error) {
        *self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(why.to_string());
    }
}

/// How long a message without files may take, from its sending to its answer. Later texts of its
/// channel wait for it, so one that is never answered must not wait as long as an upload may.
const TEXT_TIME: Duration = Duration::from_secs(30);

pub(crate) async fn run(account: AccountSession, outgoing: Outgoing, gate: Arc<Gate>, post: Post) {
    let (req_id, channel) = (outgoing.req_id, outgoing.channel.clone());
    let is_text = outgoing.attachments.is_empty();
    let sending = send(&account, outgoing, gate, &post);
    let sent = if is_text {
        let given_up = |_| Err(no_answer());
        tokio::time::timeout(TEXT_TIME, sending)
            .await
            .unwrap_or_else(given_up)
    } else {
        sending.await
    };
    let event = match sent {
        Ok(message_id) => ChatEvent::SendDone {
            req_id,
            channel,
            message_id,
        },
        Err(error) => ChatEvent::SendFailed {
            req_id,
            channel,
            error,
        },
    };
    post.event(event);
}

/// What the server answers with: the message, alone in a list.
#[derive(Deserialize)]
struct Sent {
    id: MessageId,
}

async fn send(
    account: &AccountSession,
    outgoing: Outgoing,
    gate: Arc<Gate>,
    post: &Post,
) -> Result<MessageId, RequestError> {
    let has_files = !outgoing.attachments.is_empty();
    let path = format!("/channels/{}/messages", outgoing.channel);
    let payload = payload(&outgoing);
    let body = Arc::new(Body::new(payload, outgoing.attachments));
    let outlet = Arc::new(Outlet {
        gate,
        progress: has_files.then(|| (outgoing.req_id, post.clone())),
        pace: Mutex::default(),
        failure: Mutex::default(),
    });
    let factory: BodyFactory = {
        let (body, outlet) = (Arc::clone(&body), Arc::clone(&outlet));
        Arc::new(move || body.stream(Arc::clone(&outlet) as Arc<dyn Watch>))
    };
    let response = account
        .request_streamed(
            Method::POST,
            &path,
            &body.content_type,
            body.length,
            factory,
        )
        .await;
    let response = response.map_err(|error| {
        let failure = &outlet.failure;
        let failure = failure.lock().unwrap_or_else(|error| error.into_inner());
        match failure.clone() {
            Some(why) => RequestError::Local(why),
            None => failed(error),
        }
    })?;
    let sent: Vec<Sent> = read_json(accepted(response).await?).await?;
    match sent.into_iter().next() {
        Some(message) => Ok(message.id),
        None => Err(RequestError::NoAnswer(
            "the server's answer names no message".into(),
        )),
    }
}

/// A poll goes without files, and without `content` when there is none.
fn poll_payload(outgoing: &Outgoing, poll: &PollDraft) -> Value {
    let option = |(text, emoji): &(String, Option<String>)| {
        let mut option = json!({ "text": text });
        if let Some(emoji) = emoji {
            option["emoji"] = emoji.as_str().into();
        }
        option
    };
    let mut payload = json!({
        "interactable": {
            "type": "poll",
            "question": poll.question,
            "answers": poll.options.iter().map(option).collect::<Vec<_>>(),
            "duration_ms": poll.duration_ms,
            "allow_multi_answer": poll.multi,
            "allow_custom_answers": poll.custom,
            "anonymous": poll.anonymous,
        }
    });
    if !outgoing.content.trim().is_empty() {
        payload["content"] = outgoing.content.as_str().into();
    }
    payload
}

fn files_payload(outgoing: &Outgoing) -> Value {
    let attachments: Vec<_> = outgoing
        .attachments
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let description = file.description.trim();
            json!({
                "ref": index,
                "filename": file.filename,
                "description": (!description.is_empty()).then_some(description),
                "public": file.public,
            })
        })
        .collect();
    json!({ "content": outgoing.content, "attachments": attachments })
}

fn payload(outgoing: &Outgoing) -> String {
    let mut payload = match &outgoing.poll {
        Some(poll) => poll_payload(outgoing, poll),
        None => files_payload(outgoing),
    };
    if let Some(message_id) = &outgoing.reply_to {
        payload["message_reference"] = json!({ "message_id": message_id });
    }
    payload.to_string()
}
