//! A room on a running server, joined over its real room endpoint. Built only with the `live`
//! feature, and needs an account and a channel nobody else uses:
//!
//!   PYLON_LIVE_USER=... PYLON_LIVE_PASSWORD=... PYLON_LIVE_CHANNEL=<id> \
//!     cargo test -p pylon-activities-core --features live --test live -- --nocapture
//!
//! PYLON_LIVE_SERVER is the server's plain HTTP address, 127.0.0.1:3000 unless given. It logs in
//! once, ends the room it opened, and logs out, whatever became of the session between.

use std::{env, fmt::Display, future::Future, sync::Arc, time::Duration};

use pylon_activities_api::{
    ActionReply, ActionSendResult, ActivityCatalogItem, ActivityProtocolSupport, ActivityRest,
    ChannelId, OpenRoomResponse, RestError, RestFuture, RoomConnection, RoomControllerState,
    RoomId, RoomStatus, RoomTicket, RoomViewSink, StateFrame, StateKind,
};
use pylon_activities_core::session_store::{SessionStore, TokioDeps};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    runtime::Handle,
    sync::mpsc,
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(15);

type Outcome<T> = Result<T, String>;

fn text(error: impl Display) -> String {
    error.to_string()
}

fn failed(status: Option<u16>, body: &Value, message: String) -> RestError {
    RestError {
        code: body["code"].as_str().map(str::to_owned),
        status,
        message,
    }
}

/// Just enough HTTP for a server on this machine: one request a connection.
#[derive(Clone)]
struct Http {
    server: String,
    token: Option<String>,
}

impl Http {
    async fn exchange(&self, method: &str, path: &str, body: &str) -> std::io::Result<String> {
        let authorization = self.token.as_ref();
        let authorization = authorization.map_or(String::new(), |token| {
            format!("authorization: Bearer {token}\r\n")
        });
        let request = format!(
            "{method} {path} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\npylon-api-version: 1\r\n\
             content-type: application/json\r\n{authorization}content-length: {}\r\n\r\n{body}",
            self.server,
            body.len()
        );
        let mut stream = TcpStream::connect(&self.server).await?;
        stream.write_all(request.as_bytes()).await?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await?;
        Ok(answer)
    }

    async fn call(self, method: &str, path: &str, body: Value) -> Result<Value, RestError> {
        let failure = |message: String| failed(None, &Value::Null, message);
        let body = match body {
            Value::Null => String::new(),
            body => body.to_string(),
        };
        let answer = timeout(PATIENCE, self.exchange(method, path, &body))
            .await
            .map_err(|_| failure(format!("{method} {path}: no answer")))?
            .map_err(|error| failure(format!("{method} {path}: {error}")))?;
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
        let status: Option<u16> = head
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok());
        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        match status {
            Some(200..=299) => Ok(body),
            _ => {
                let message = format!("{method} {path}: {status:?} {}", body["code"]);
                Err(failed(status, &body, message))
            }
        }
    }

    fn rest<T: DeserializeOwned + Send + 'static>(
        &self,
        method: &'static str,
        path: String,
        body: Value,
    ) -> RestFuture<T> {
        let http = self.clone();
        Box::pin(async move {
            let answer = http.call(method, &path, body).await?;
            serde_json::from_value(answer)
                .map_err(|error| failed(None, &Value::Null, format!("{method} {path}: {error}")))
        })
    }
}

impl ActivityRest for Http {
    fn list_activities(&self) -> RestFuture<Vec<ActivityCatalogItem>> {
        self.rest("GET", "/activities".to_owned(), Value::Null)
    }

    fn open_room(&self, channel_id: &ChannelId, activity_id: &str) -> RestFuture<OpenRoomResponse> {
        let path = format!("/channels/{channel_id}/activities");
        self.rest("POST", path, json!({ "activity_id": activity_id }))
    }

    fn room_ticket(&self, room_id: &RoomId) -> RestFuture<RoomTicket> {
        let path = format!("/activities/rooms/{room_id}/ticket");
        self.rest("POST", path, Value::Null)
    }

    fn end_room(&self, room_id: &RoomId) -> RestFuture<()> {
        self.rest(
            "DELETE",
            format!("/activities/rooms/{room_id}"),
            Value::Null,
        )
    }
}

enum Heard {
    State(StateFrame),
    Reply(ActionReply),
    Status(Box<RoomControllerState>),
}

struct View(mpsc::UnboundedSender<Heard>);

impl RoomViewSink for View {
    fn on_state(&self, frame: StateFrame) {
        let _ = self.0.send(Heard::State(frame));
    }

    fn on_reply(&self, reply: ActionReply) {
        let _ = self.0.send(Heard::Reply(reply));
    }

    fn on_status(&self, state: RoomControllerState) {
        let _ = self.0.send(Heard::Status(Box::new(state)));
    }
}

async fn within<T>(what: &str, future: impl Future<Output = Option<T>>) -> Outcome<T> {
    timeout(PATIENCE, future)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| format!("no {what} in {PATIENCE:?}"))
}

/// Joins the room just opened, sits down, and leaves.
async fn play(rest: Arc<Http>, opened: OpenRoomResponse, me: &str) -> Outcome<()> {
    let room_id = opened.room.id.clone();
    if opened.ticket.url.is_none() {
        return Err("the server gives no room endpoint (the ticket has no url)".to_owned());
    }
    println!(
        "opened a {} room, {} certificate hashes",
        opened.room.activity_id,
        opened.ticket.cert_hashes.len()
    );
    let deps = TokioDeps::new(Handle::current(), rest.clone());
    let store = SessionStore::new(Arc::new(deps));
    let room = store.join(opened.room, opened.ticket);
    let (sink, mut heard) = mpsc::unbounded_channel();
    let view = room.attach(Box::new(View(sink)));

    let (joined, snapshot) = within("join and snapshot", async {
        let (mut joined, mut snapshot) = (None, None);
        while joined.is_none() || snapshot.is_none() {
            match heard.recv().await? {
                Heard::Status(state) if state.status == RoomStatus::Joined => joined = Some(state),
                Heard::State(frame) if snapshot.is_none() => snapshot = Some(frame),
                _ => {}
            }
        }
        joined.zip(snapshot)
    })
    .await?;
    assert_eq!(
        joined.you.as_ref().map(ToString::to_string).as_deref(),
        Some(me)
    );
    assert_eq!(joined.creator, joined.you);
    assert_eq!(snapshot.kind, StateKind::Snapshot);
    let view_state: Value = serde_json::from_slice(&snapshot.payload).map_err(text)?;
    assert_eq!(view_state["board"].as_array().map(Vec::len), Some(9));
    println!(
        "joined, clock offset {} ms, first snapshot generation {}",
        joined.clock_offset_ms, snapshot.generation
    );

    // The creator is seated on joining, so standing up is an action that is always taken.
    let sent = room.send_action(view.view_id(), 9, json!({"type": "stand"}));
    assert_eq!(sent, ActionSendResult::Sent);
    let mut newest = snapshot.generation;
    let applied = within("answer and the state it made", async {
        let mut applied = None;
        while applied.is_none_or(|applied| newest < applied) {
            match heard.recv().await? {
                Heard::Reply(ActionReply::Ok { id: 9, generation }) => applied = Some(generation),
                Heard::Reply(other) => {
                    println!("refused: {other:?}");
                    return None;
                }
                Heard::State(frame) => newest = frame.generation,
                Heard::Status(_) => {}
            }
        }
        applied
    })
    .await?;
    println!("stood up: answered with generation {applied}, state now at {newest}");

    // What a reconnect would ask for.
    let again = rest.room_ticket(&room_id).await.map_err(text)?;
    assert!(again.url.is_some());

    store.release(&room_id);
    // Lets the leave reach the server before the room is ended.
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("left");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tic_tac_toe_room_is_opened_joined_acted_in_left_and_ended() {
    let var = |name: &str| env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let (user, password) = (var("PYLON_LIVE_USER"), var("PYLON_LIVE_PASSWORD"));
    let channel = ChannelId::parse(&var("PYLON_LIVE_CHANNEL")).expect("a channel id");
    let mut http = Http {
        server: env::var("PYLON_LIVE_SERVER").unwrap_or_else(|_| "127.0.0.1:3000".to_owned()),
        token: None,
    };

    let server = http.clone().call("GET", "/server", Value::Null);
    let server = server.await.unwrap();
    let support: ActivityProtocolSupport =
        serde_json::from_value(server["protocols"].clone()).unwrap();
    assert!(support.supported());

    let login = json!({"username": user, "password": password, "device_name": "activities-live"});
    let login = http.clone().call("POST", "/auth/login", login);
    let login = login.await.unwrap();
    http.token = login["access_token"].as_str().map(str::to_owned);
    assert!(http.token.is_some());
    let me = login["client"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    let rest = Arc::new(http.clone());
    let outcome = async {
        let catalogue = rest.list_activities().await.map_err(text)?;
        println!("{} activities", catalogue.len());
        let known = catalogue.iter().any(|item| item.id == "tic_tac_toe");
        if !known {
            return Err("the server has no tic_tac_toe".to_owned());
        }
        let opened = rest
            .open_room(&channel, "tic_tac_toe")
            .await
            .map_err(text)?;
        let room_id = opened.room.id.clone();
        // On its own task, so that a failed assertion does not leave the room open.
        let (playing, me) = (rest.clone(), me.clone());
        let played = tokio::spawn(async move { play(playing, opened, &me).await }).await;
        let ended = rest.end_room(&room_id).await;
        // The server closes a room itself once its last client has left.
        let gone = matches!(&ended, Err(error) if error.code.as_deref() == Some("room_not_found"));
        println!("ended the room: {ended:?}");
        let after = rest.room_ticket(&room_id).await;
        let after = after.err().and_then(|error| error.code);
        if after.as_deref() != Some("room_not_found") {
            return Err(format!("the room is still open: {after:?}"));
        }
        played.map_err(text)??;
        if ended.is_ok() || gone {
            Ok(())
        } else {
            Err("the room could not be ended".to_owned())
        }
    };
    let outcome: Outcome<()> = outcome.await;
    let logout = http.call("POST", "/auth/logout", Value::Null).await;
    println!("logged out: {}", logout.is_ok());
    outcome.unwrap();
    logout.unwrap();
}
