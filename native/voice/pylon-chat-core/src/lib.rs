//! The chat engine: one task that turns the interface's `ChatCommand`s into requests, and what the
//! server says into `ChatEvent`s.
//!
//! It signs nobody in and opens no socket. The call core tells it of each session
//! (`SessionLifecycle`), with the account to make requests on, a way to send on the event socket
//! and a copy of everything that comes in on it. It keeps no messages: what a client shows is its
//! model's.

mod accounts;
mod activities;
mod admin;
mod channel_files;
mod download;
mod fetch;
mod foreign;
mod history;
mod intake;
mod messages;
mod multipart;
mod order;
mod pace;
mod parts;
mod people;
mod polls;
mod presence;
mod request;
mod roster;
mod send;
mod session;
mod wire;

use std::{
    collections::HashSet,
    sync::{Arc, Weak},
};

use pylon_activities_api::ActivityRest;
use pylon_call_core::{BusEvent, SessionLifecycle, SessionLifecycleSink};
use pylon_chat_api::{
    ChatCommand, ChatCore, ChatEvent, ChatEventSink, Epoch, FileParts, NO_SESSION, VideoLookup,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::debug;

use crate::{
    accounts::Accounts,
    activities::{Activities, SessionAsk},
    parts::{Parts, PieceAsk, Shared},
    session::{Post, Posted, Session},
};

/// What the program tells the chat core once.
#[derive(Debug, Clone)]
pub struct ChatConfig {
    /// What a sign-in by registering or by a reset code is listed as among the account's devices.
    pub device_name: String,
    /// Takes the place of `https://<host>` for the requests that need no session. For tests.
    pub api_base: Option<String>,
}

enum Input {
    Command(Epoch, ChatCommand),
    Lifecycle(Box<SessionLifecycle>),
    /// A file was opened to be read in parts.
    Open(Epoch, Weak<Shared>),
    Piece(Epoch, PieceAsk),
    /// A request whose answer goes to whoever made it.
    Ask(Epoch, SessionAsk),
}

/// The way in to `run_chat`, for the interface (`ChatCore`) and for the call core
/// (`lifecycle_sink`).
#[derive(Clone)]
pub struct ChatHandle {
    inputs: UnboundedSender<Input>,
}

/// What came in through a `ChatHandle`, for `run_chat` to read.
pub struct ChatInbox {
    inputs: UnboundedReceiver<Input>,
}

/// The two ends of the way in. Commands given before `run_chat` runs wait for it.
pub fn chat_channel() -> (ChatHandle, ChatInbox) {
    let (tx, rx) = unbounded_channel();
    (ChatHandle { inputs: tx }, ChatInbox { inputs: rx })
}

impl ChatHandle {
    /// What `run_client_with_lifecycle` is given.
    pub fn lifecycle_sink(&self) -> SessionLifecycleSink {
        let inputs = self.inputs.clone();
        Arc::new(move |event| {
            let _ = inputs.send(Input::Lifecycle(Box::new(event)));
        })
    }
}

impl ChatCore for ChatHandle {
    fn send(&self, epoch: Epoch, command: ChatCommand) {
        let _ = self.inputs.send(Input::Command(epoch, command));
    }

    /// The file holds the core up no longer than this handle and its sinks do.
    fn open_file(&self, epoch: Epoch, url: String) -> Arc<dyn FileParts> {
        Arc::new(Parts::open(epoch, url, self.inputs.downgrade()))
    }

    fn activities(&self, epoch: Epoch) -> Arc<dyn ActivityRest> {
        let inputs = self.inputs.downgrade();
        Arc::new(Activities { epoch, inputs })
    }

    fn describe_video(&self, epoch: Epoch, video_id: &str) -> VideoLookup {
        let inputs = self.inputs.downgrade();
        Activities { epoch, inputs }.describe(video_id)
    }
}

/// Runs the chat core until every `ChatHandle` and lifecycle sink is gone. Every event is told from
/// this one task, which is why none of a session can follow its `SessionClosed`.
pub async fn run_chat(config: ChatConfig, mut inbox: ChatInbox, events: ChatEventSink) {
    let (posts, mut posted) = unbounded_channel();
    let mut accounts = Accounts::new(config, Post::new(NO_SESSION, posts.clone()));
    let mut live: Option<Session> = None;
    // The kinds of dispatch already warned about.
    let mut unreadable = HashSet::new();
    loop {
        tokio::select! {
            biased;
            input = inbox.inputs.recv() => match input {
                None => break,
                Some(Input::Command(epoch, command)) => {
                    let Some(command) = accounts.take(command) else { continue };
                    match live.as_mut().filter(|session| session.epoch == epoch) {
                        Some(session) => session.command(command),
                        None => debug!(epoch, "a command of a session that is not live"),
                    }
                }
                Some(Input::Lifecycle(event)) => {
                    lifecycle(*event, &mut live, &posts, &events, &mut unreadable);
                }
                Some(Input::Open(epoch, file)) => {
                    match live.as_mut().filter(|session| session.epoch == epoch) {
                        Some(session) => session.files.add(file),
                        None => {
                            if let Some(file) = file.upgrade() {
                                file.end("the session is over");
                            }
                        }
                    }
                }
                // Of a session that is not live it is dropped, and its file is over already.
                Some(Input::Piece(epoch, ask)) => {
                    if let Some(session) = live.as_mut().filter(|session| session.epoch == epoch) {
                        session.piece(ask);
                    }
                }
                // Dropped with a session that is not live, which tells whoever waits.
                Some(Input::Ask(epoch, ask)) => {
                    if let Some(session) = live.as_mut().filter(|session| session.epoch == epoch) {
                        ask(session);
                    }
                }
            },
            Some((epoch, posted)) = posted.recv() => {
                if epoch == NO_SESSION {
                    if let Posted::Event(event) = posted {
                        events(epoch, event);
                    }
                } else if let Some(session) = live.as_mut().filter(|live| live.epoch == epoch) {
                    for event in session.posted(posted) {
                        events(epoch, event);
                    }
                }
            }
            event = heard(&mut live) => {
                if let Some(session) = live.as_mut() {
                    match event {
                        Some(event) => {
                            if matches!(event, BusEvent::Connected { .. }) {
                                session.acknowledge_lost();
                            }
                            for event in session.intake.hear(event, &mut unreadable) {
                                events(session.epoch, event);
                            }
                        }
                        None => session.tap = None,
                    }
                }
            }
        }
    }
    close(&mut live, &events);
}

/// The next event of the live session's event socket. `None` at its end.
async fn heard(live: &mut Option<Session>) -> Option<BusEvent> {
    match live.as_mut().and_then(|session| session.tap.as_mut()) {
        Some(tap) => tap.recv().await,
        None => std::future::pending().await,
    }
}

fn lifecycle(
    event: SessionLifecycle,
    live: &mut Option<Session>,
    posts: &UnboundedSender<(Epoch, Posted)>,
    events: &ChatEventSink,
    unreadable: &mut HashSet<String>,
) {
    match event {
        SessionLifecycle::Online {
            epoch,
            me,
            account,
            bus_sender,
            bus_events,
            ..
        } => {
            close(live, events);
            let post = Post::new(epoch, posts.clone());
            *live = Some(Session::new(account, bus_sender, bus_events, post));
            events(epoch, ChatEvent::SessionOpened { me });
        }
        SessionLifecycle::ServerInfo { epoch, info } => {
            if live.as_ref().is_some_and(|session| session.epoch == epoch) {
                let limits = wire::server_limits(info.limits.as_ref());
                events(epoch, ChatEvent::ServerLimits(limits));
                let support = wire::activity_support(info.protocols);
                events(epoch, ChatEvent::ActivitySupport(support));
            }
        }
        SessionLifecycle::Presences { epoch, presences } => {
            let Some(session) = live.as_mut().filter(|session| session.epoch == epoch) else {
                return;
            };
            // What the socket said before the answer came is still to be read, and which of the
            // two is newer is known only once it is.
            while let Some(event) = session.tap.as_mut().and_then(|tap| tap.try_recv().ok()) {
                for event in session.intake.hear(event, unreadable) {
                    events(epoch, event);
                }
            }
            events(epoch, session.intake.synced(presences));
        }
        SessionLifecycle::SignedOut { epoch } => {
            if live.as_ref().is_some_and(|session| session.epoch == epoch) {
                close(live, events);
            }
        }
    }
}

/// Ends the live session: its requests are given up, and what they still post is of no live epoch.
fn close(live: &mut Option<Session>, events: &ChatEventSink) {
    if let Some(session) = live.take() {
        let epoch = session.epoch;
        drop(session);
        events(epoch, ChatEvent::SessionClosed);
    }
}
