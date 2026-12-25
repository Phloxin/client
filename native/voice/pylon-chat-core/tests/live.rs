//! An activity room on a running server, opened and ended through the chat core and seen on the
//! event socket. Built only with the `live` feature, and needs an account and a channel nobody else
//! uses:
//!
//!   PYLON_LIVE_USER=... PYLON_LIVE_PASSWORD=... PYLON_LIVE_CHANNEL=<id> \
//!     cargo test -p pylon-chat-core --features live --test live -- --nocapture
//!
//! PYLON_LIVE_SERVER is the server's plain HTTP address, 127.0.0.1:3000 unless given. It logs in
//! once, ends the room it opened, and logs out, whatever became of the rest.

mod common;

use std::{env, time::Duration};

use common::{Chat, WAIT};
use pylon_activities_api::OpenRoomResponse;
use pylon_call_core::{
    AccountSession, AuthTiming, BusConfig, EventBus, SessionLifecycle, auth::default_tls_config,
};
use pylon_chat_api::{ActivityError, ChannelId, ChatCore, ChatEvent, MessageKind, RoomId};
use tokio::sync::mpsc::unbounded_channel;

const EPOCH: u64 = 1;
const ACTIVITY: &str = "tic_tac_toe";

type Outcome<T> = Result<T, String>;

/// The first thing the core says that `pick` takes, passing over what others do on the server.
async fn heard<T>(
    chat: &mut Chat,
    what: &str,
    mut pick: impl FnMut(ChatEvent) -> Option<T>,
) -> Outcome<T> {
    let found = async {
        loop {
            let (_, event) = chat.events.recv().await?;
            if let Some(found) = pick(event) {
                return Some(found);
            }
        }
    };
    let found = tokio::time::timeout(WAIT, found).await.ok().flatten();
    found.ok_or_else(|| format!("no {what}"))
}

async fn signed_in(chat: &mut Chat) -> Outcome<()> {
    let supported = heard(chat, "word on the activities", |event| match event {
        ChatEvent::ActivitySupport(support) => Some(support.supported()),
        _ => None,
    });
    if !supported.await? {
        return Err("the server does not speak our version of the rooms".into());
    }
    let rooms = heard(chat, "ready", |event| match event {
        ChatEvent::ReadyChat { rooms, .. } => Some(rooms.len()),
        _ => None,
    });
    println!("ready, with {} open rooms", rooms.await?);
    let known = chat.handle.activities(EPOCH).list_activities().await;
    let known = known.map_err(|error| error.to_string())?;
    println!("{} activities", known.len());
    let ours = known.iter().any(|it| it.id == ACTIVITY);
    ours.then_some(())
        .ok_or_else(|| format!("the server has no {ACTIVITY}"))
}

/// Looks at the room that was opened, ends it, and looks at what is left of it.
async fn look_and_end(
    chat: &mut Chat,
    channel: &ChannelId,
    opened: &OpenRoomResponse,
) -> Outcome<()> {
    let rest = chat.handle.activities(EPOCH);
    let id = &opened.room.id;
    let room = heard(chat, "ActivityRoomOpened", |event| match event {
        ChatEvent::ActivityRoomOpened(room) if room.id == *id => Some(room),
        _ => None,
    });
    assert_eq!(room.await?, opened.room);
    let message = heard(chat, "activity message", |event| match event {
        ChatEvent::MessageCreated(message) => {
            let of_the_room = message
                .activity
                .as_ref()
                .is_some_and(|it| it.room_id == *id);
            of_the_room.then_some(message)
        }
        _ => None,
    });
    let message = message.await?;
    let card = message.activity.as_ref().unwrap();
    assert_eq!(message.kind, MessageKind::Activity);
    assert_eq!(message.channel_id, *channel);
    assert_eq!(card.activity_id, ACTIVITY);
    assert_eq!(message.label.as_ref(), Some(&card.name));
    assert_eq!(card.ended, None);
    println!("the room was told of, and its card, \"{}\"", card.name);

    let ticket = rest.room_ticket(id).await;
    let ticket = ticket.map_err(|error| error.to_string())?;
    println!(
        "another ticket, {} URL, {} certificate hashes",
        if ticket.url.is_some() { "with a" } else { "no" },
        ticket.cert_hashes.len()
    );

    let ended = rest.end_room(id).await;
    ended.map_err(|error| error.to_string())?;
    let (mut closed, mut last) = (false, None);
    // Either may come first.
    heard(chat, "ActivityRoomClosed and the ended card", |event| {
        match event {
            ChatEvent::ActivityRoomClosed(room) if room.room_id == *id => {
                assert_eq!(room.channel_id, *channel);
                closed = true;
            }
            ChatEvent::MessageUpdated { message: now, .. } if now.id == message.id => {
                last = now.activity.and_then(|card| card.ended);
            }
            _ => {}
        }
        (closed && last.is_some()).then_some(())
    })
    .await?;
    let last = last.unwrap();
    assert!(last.participants.is_empty() && last.results.is_none());
    println!(
        "closed, and the card says it lasted {} ms",
        last.duration_ms
    );
    Ok(())
}

/// Whether the room is over, ended here if it was not.
async fn is_over(chat: &Chat, room: &RoomId) -> bool {
    let rest = chat.handle.activities(EPOCH);
    let _ = rest.end_room(room).await;
    let again = rest.end_room(room).await;
    again.map_err(ActivityError::from) == Err(ActivityError::RoomNotFound)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tic_tac_toe_room_is_opened_seen_ended_and_seen_as_ended() {
    let var = |name: &str| env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let (user, password) = (var("PYLON_LIVE_USER"), var("PYLON_LIVE_PASSWORD"));
    let channel = ChannelId::parse(&var("PYLON_LIVE_CHANNEL")).expect("a channel id");
    let server = env::var("PYLON_LIVE_SERVER").unwrap_or_else(|_| "127.0.0.1:3000".to_owned());

    let tls = default_tls_config();
    let base = format!("http://{server}");
    let timing = AuthTiming::default();
    let account = AccountSession::login_at_base(&tls, base, &user, &password, "Chat live", timing);
    let account = account.await.expect("signed in");
    let info = account.server_info().await;

    let mut chat = Chat::start();
    let (tap, bus_events) = unbounded_channel();
    let config = BusConfig {
        ws_url: format!("ws://{server}/ws?v=1"),
        ..BusConfig::for_host(&server)
    };
    let mut bus = EventBus::start_tapped(tls, account.clone(), config, Some(tap));
    chat.tell(SessionLifecycle::Online {
        epoch: EPOCH,
        server,
        me: account.client().expect("our account").id,
        account: account.clone(),
        bus_sender: bus.sender(),
        bus_events,
    });

    let outcome = async {
        let info = info.map_err(|error| error.to_string())?;
        chat.tell(SessionLifecycle::ServerInfo { epoch: EPOCH, info });
        signed_in(&mut chat).await?;
        let rest = chat.handle.activities(EPOCH);
        let opened = rest.open_room(&channel, ACTIVITY).await;
        let opened = opened.map_err(|error| error.to_string())?;
        let id = opened.room.id.clone();
        // On its own task, so that a failed assertion leaves neither the room open nor us signed in.
        let looked = tokio::spawn(async move {
            let looked = look_and_end(&mut chat, &channel, &opened).await;
            (chat, looked)
        });
        match looked.await {
            Ok((chat, looked)) => {
                let over = is_over(&chat, &id).await;
                chat.tell(SessionLifecycle::SignedOut { epoch: EPOCH });
                looked.and(
                    over.then_some(())
                        .ok_or("the room is still open".to_owned()),
                )
            }
            Err(error) => {
                let path = format!("/activities/rooms/{id}");
                let ended = account.request_json(reqwest::Method::DELETE, &path, None, |_| {});
                println!("ended the room: {}", ended.await.is_ok());
                Err(error.to_string())
            }
        }
    };
    let outcome: Outcome<()> = outcome.await;
    bus.close(Duration::from_secs(2)).await;
    account.logout().await;
    println!("logged out: {}", !account.is_authenticated());
    outcome.unwrap();
}
