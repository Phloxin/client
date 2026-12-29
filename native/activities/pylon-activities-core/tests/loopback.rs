//! Room sessions against a WebTransport server in this process, with a self-signed certificate
//! that the client accepts by its hash.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use pylon_activities_api::{
    ActionReply, ActionSendResult, ActivityCatalogItem, ActivityRest, ActivityRoom, ChannelId,
    OpenRoomResponse, RestError, RestFuture, RoomConnection, RoomControllerState, RoomId,
    RoomStatus, RoomTicket, RoomViewSink, StateFrame, StateKind,
    frames::{FrameReader, decode_control, decode_datagram, encode_control, encode_datagram},
};
use pylon_activities_core::{
    session_store::{SessionStore, TokioDeps, certificate_hashes},
    transport::{
        CertHash, MAX_CONTROL_FRAME, MAX_STATE_FRAME, RoomSession, SessionEvent,
        WebTransportSession, open_room_session,
    },
};
use serde_json::{Value, json};
use tokio::{runtime::Handle, sync::mpsc, time::timeout};
use wtransport::{
    Connection, Endpoint, Identity, RecvStream, SendStream, ServerConfig, VarInt,
    endpoint::{SessionRequest, endpoint_side},
    error::ConnectionError,
};

/// Longer than anything here takes, so that a hang fails the test.
const PATIENCE: Duration = Duration::from_secs(10);

struct Server {
    endpoint: Endpoint<endpoint_side::Server>,
    address: SocketAddr,
    hash: CertHash,
}

impl Server {
    fn start() -> Self {
        let identity = Identity::self_signed(["pylon-activities"]).unwrap();
        let hash = *identity.certificate_chain().as_slice()[0].hash().as_ref();
        let config = ServerConfig::builder()
            .with_bind_address((Ipv4Addr::LOCALHOST, 0).into())
            .with_identity(identity)
            .build();
        let endpoint = Endpoint::server(config).unwrap();
        let address = endpoint.local_addr().unwrap();
        Self {
            endpoint,
            address,
            hash,
        }
    }

    fn url(&self) -> String {
        format!("https://{}/rooms/r1?v=1", self.address)
    }

    fn open(&self, hash: CertHash) -> Client {
        self.open_on(&Handle::current(), hash, |_| {})
    }

    /// Opens a session on `runtime` that does `on_event` with each event before the test hears it.
    fn open_on(
        &self,
        runtime: &Handle,
        hash: CertHash,
        on_event: impl Fn(&SessionEvent) + Send + Sync + 'static,
    ) -> Client {
        let (events, heard) = mpsc::unbounded_channel();
        let session = open_room_session(
            runtime,
            self.url(),
            "the-ticket".to_owned(),
            vec![hash],
            Box::new(move |event| {
                on_event(&event);
                let _ = events.send(event);
            }),
        );
        Client { session, heard }
    }

    async fn request(&self) -> SessionRequest {
        let incoming = timeout(PATIENCE, self.endpoint.accept()).await.unwrap();
        incoming.await.unwrap()
    }

    /// The next session, past its `join`.
    async fn accept(&self) -> Peer {
        let request = self.request().await;
        assert_eq!(request.path(), "/rooms/r1?v=1");
        let connection = request.accept().await.unwrap();
        let (send, recv) = connection.accept_bi().await.unwrap();
        let mut peer = Peer {
            connection,
            send,
            recv,
            frames: FrameReader::default(),
        };
        let join = peer.control().await.unwrap();
        assert_eq!(join["t"], "join");
        assert!(join["ticket"].is_string());
        peer
    }

    async fn joined(&self) -> (Client, Peer) {
        let mut client = self.open(self.hash);
        let mut peer = self.accept().await;
        peer.say(joined()).await;
        assert_eq!(client.control().await, joined());
        (client, peer)
    }
}

fn joined() -> Value {
    json!({"t": "joined", "you": "2", "creator": "1", "clients": ["1", "2"], "now_ms": 5})
}

/// The server's side of a session.
struct Peer {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
    frames: FrameReader,
}

impl Peer {
    async fn say(&mut self, message: Value) {
        let frame = encode_control(&message).unwrap();
        self.send.write_all(&frame).await.unwrap();
    }

    /// The next control frame, or None at the end of the stream. The tests send one at a time.
    async fn control(&mut self) -> Option<Value> {
        let mut chunk = [0; 4096];
        loop {
            let read = timeout(PATIENCE, self.recv.read(&mut chunk)).await.unwrap();
            let mut bodies = self.frames.push(&chunk[..read.ok()??]);
            if let Some(body) = bodies.pop() {
                assert!(bodies.is_empty());
                return Some(Value::Object(decode_control(&body).unwrap()));
            }
        }
    }
}

fn state_frame(kind: u8, generation: u32, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(5 + payload.len()).unwrap();
    [
        &length.to_be_bytes(),
        [kind].as_slice(),
        &generation.to_be_bytes(),
        payload,
    ]
    .concat()
}

struct Client {
    session: WebTransportSession,
    heard: mpsc::UnboundedReceiver<SessionEvent>,
}

impl Client {
    async fn next(&mut self) -> SessionEvent {
        timeout(PATIENCE, self.heard.recv()).await.unwrap().unwrap()
    }

    async fn control(&mut self) -> Value {
        match self.next().await {
            SessionEvent::Control(message) => Value::Object(message),
            other => panic!("expected a control frame, got {other:?}"),
        }
    }

    async fn end(&mut self) -> Option<String> {
        match self.next().await {
            SessionEvent::End(error) => error,
            other => panic!("expected the end, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_session_joins_and_carries_state_and_control_frames() {
    let server = Server::start();
    let mut client = server.open(server.hash);
    let mut peer = server.accept().await;
    peer.say(joined()).await;
    assert_eq!(client.control().await, joined());

    // More than one read's worth, and cut in the middle of the next frame's length.
    let snapshot = vec![7; 40_000];
    let mut states = peer.connection.open_uni().await.unwrap().await.unwrap();
    let frames = [state_frame(0, 1, &snapshot), state_frame(1, 2, b"delta")].concat();
    let (first, second) = frames.split_at(4 + 5 + snapshot.len() + 2);
    states.write_all(first).await.unwrap();
    let frame = |kind, generation, payload: &[u8]| {
        SessionEvent::State(StateFrame {
            kind,
            generation,
            payload: payload.into(),
        })
    };
    assert_eq!(
        client.next().await,
        frame(StateKind::Snapshot, 1, &snapshot)
    );
    states.write_all(second).await.unwrap();
    assert_eq!(client.next().await, frame(StateKind::Delta, 2, b"delta"));

    client
        .session
        .send(encode_control(&json!({"t": "action", "id": 1, "data": {}})).unwrap());
    assert_eq!(
        peer.control().await.unwrap(),
        json!({"t": "action", "id": 1, "data": {}})
    );
    let ok = json!({"t": "ok", "id": 1, "generation": 2});
    peer.say(ok.clone()).await;
    assert_eq!(client.control().await, ok);
}

#[tokio::test]
async fn datagrams_go_both_ways_and_one_not_newer_than_the_last_is_dropped() {
    let server = Server::start();
    let (mut client, peer) = server.joined().await;

    for (seq, payload) in [(5, b"a"), (4, b"b"), (5, b"c"), (6, b"d")] {
        let datagram = encode_datagram(seq, payload);
        peer.connection.send_datagram(datagram).unwrap();
        // One at a time, so that they arrive in this order.
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    peer.connection.send_datagram([0, 0, 9]).unwrap();
    assert_eq!(client.next().await, SessionEvent::Volatile(b"a".to_vec()));
    assert_eq!(client.next().await, SessionEvent::Volatile(b"d".to_vec()));

    for payload in [b"x", b"y"] {
        client.session.send_datagram(payload);
    }
    let mut got = Vec::new();
    for _ in 0..2 {
        let datagram = timeout(PATIENCE, peer.connection.receive_datagram());
        let datagram = datagram.await.unwrap().unwrap();
        let (seq, payload) = decode_datagram(&datagram).unwrap();
        got.push((seq, payload.to_vec()));
    }
    got.sort();
    assert_eq!(got, [(1, b"x".to_vec()), (2, b"y".to_vec())]);
    // One too large for the path is lost, not an end.
    client.session.send_datagram(&[0; 100_000]);
    client.session.send_datagram(b"z");
    let after = timeout(PATIENCE, peer.connection.receive_datagram());
    let after = after.await.unwrap().unwrap();
    assert_eq!(decode_datagram(&after).unwrap().1, b"z");
}

#[tokio::test]
async fn a_leave_reaches_the_server_and_ends_with_its_close() {
    let server = Server::start();
    let (client, mut peer) = server.joined().await;
    let started = Instant::now();
    client.session.leave();
    // As the store does: the handle goes at once.
    let Client { session, mut heard } = client;
    drop(session);
    assert_eq!(peer.control().await.unwrap(), json!({"t": "leave"}));
    assert_eq!(peer.control().await, None);
    peer.connection.close(VarInt::from_u32(0), b"");
    let end = timeout(PATIENCE, heard.recv()).await.unwrap();
    assert_eq!(end, Some(SessionEvent::End(None)));
    assert!(started.elapsed() < Duration::from_millis(1000));
}

#[tokio::test]
async fn a_leave_the_server_does_not_answer_closes_after_a_second() {
    let server = Server::start();
    let (mut client, peer) = server.joined().await;
    let started = Instant::now();
    client.session.leave();
    assert_eq!(client.end().await, None);
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(1000), "{took:?}");
    assert!(took < Duration::from_millis(1500), "{took:?}");
    let closed = timeout(PATIENCE, peer.connection.closed()).await.unwrap();
    assert!(
        matches!(closed, ConnectionError::ApplicationClosed(_)),
        "{closed:?}"
    );
}

#[tokio::test]
async fn a_close_or_a_dropped_handle_ends_the_session_without_a_leave() {
    let server = Server::start();
    for drops in [false, true] {
        let (client, mut peer) = server.joined().await;
        let Client { session, mut heard } = client;
        if drops {
            drop(session);
        } else {
            session.close();
        }
        assert_eq!(peer.control().await, None);
        let end = timeout(PATIENCE, heard.recv()).await.unwrap();
        assert_eq!(end, Some(SessionEvent::End(None)));
    }
}

#[tokio::test]
async fn a_connection_the_server_drops_ends_the_session_with_the_reason() {
    let server = Server::start();
    let (mut client, peer) = server.joined().await;
    peer.connection
        .close(VarInt::from_u32(4001), b"bad payload");
    let error = client.end().await.unwrap();
    assert!(error.contains("bad payload"), "{error}");
    // Nothing is sent, or breaks, after the end.
    client.session.send_datagram(b"late");
    client.session.send(vec![0; 4]);
    client.session.leave();
}

#[tokio::test]
async fn a_closed_frame_is_heard_before_the_end() {
    let server = Server::start();
    let (mut client, mut peer) = server.joined().await;
    let closed = json!({"t": "closed", "reason": "forced"});
    peer.say(closed.clone()).await;
    peer.send.finish().await.unwrap();
    assert_eq!(client.control().await, closed);
    assert_eq!(client.end().await, None);
}

#[tokio::test]
async fn a_closed_frame_that_comes_together_with_the_close_is_heard_before_the_end() {
    let server = Server::start();
    // One thread of its own, which can be kept from running anything.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let mut client = server.open_on(runtime.handle(), server.hash, |_| {});
    let mut peer = server.accept().await;
    let (enter, mut entered) = mpsc::unbounded_channel();
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    runtime.spawn(async move {
        enter.send(()).unwrap();
        wait.recv_timeout(PATIENCE).unwrap();
    });
    timeout(PATIENCE, entered.recv()).await.unwrap().unwrap();
    let closed = json!({"t": "closed", "reason": "forced"});
    peer.say(closed.clone()).await;
    // Out before the close, which would take it back.
    tokio::time::sleep(Duration::from_millis(50)).await;
    peer.connection.close(VarInt::from_u32(0), b"");
    tokio::time::sleep(Duration::from_millis(50)).await;
    go_on.send(()).unwrap();
    assert_eq!(client.control().await, closed);
    assert_eq!(client.end().await, None);
    runtime.shutdown_background();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_closed_frame_that_comes_with_the_close_while_a_datagram_is_reported_is_heard() {
    let server = Server::start();
    let (enter, mut entered) = mpsc::unbounded_channel();
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let mut client = server.open_on(&Handle::current(), server.hash, move |event| {
        if matches!(event, SessionEvent::Volatile(_)) {
            enter.send(()).unwrap();
            // The connection goes on on another thread.
            tokio::task::block_in_place(|| wait.lock().unwrap().recv_timeout(PATIENCE).unwrap());
        }
    });
    let mut peer = server.accept().await;
    peer.say(joined()).await;
    assert_eq!(client.control().await, joined());
    let datagram = encode_datagram(1, b"a");
    peer.connection.send_datagram(datagram).unwrap();
    timeout(PATIENCE, entered.recv()).await.unwrap().unwrap();
    let closed = json!({"t": "closed", "reason": "forced"});
    peer.say(closed.clone()).await;
    // Out before the close, which would take it back.
    tokio::time::sleep(Duration::from_millis(50)).await;
    peer.connection.close(VarInt::from_u32(0), b"");
    tokio::time::sleep(Duration::from_millis(50)).await;
    go_on.send(()).unwrap();
    assert_eq!(client.next().await, SessionEvent::Volatile(b"a".to_vec()));
    assert_eq!(client.control().await, closed);
    assert_eq!(client.end().await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_state_frame_being_reported_as_the_session_closes_comes_before_the_end() {
    let server = Server::start();
    let (enter, mut entered) = mpsc::unbounded_channel();
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let mut client = server.open_on(&Handle::current(), server.hash, move |event| {
        if matches!(event, SessionEvent::State(_)) {
            enter.send(()).unwrap();
            // The other tasks of this thread go on on another.
            tokio::task::block_in_place(|| wait.lock().unwrap().recv_timeout(PATIENCE).unwrap());
        }
    });
    let peer = server.accept().await;
    let mut states = peer.connection.open_uni().await.unwrap().await.unwrap();
    states.write_all(&state_frame(0, 1, b"{}")).await.unwrap();
    timeout(PATIENCE, entered.recv()).await.unwrap().unwrap();
    client.session.close();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(client.heard.try_recv().is_err());
    go_on.send(()).unwrap();
    assert!(matches!(client.next().await, SessionEvent::State(_)));
    assert_eq!(client.end().await, None);
}

#[tokio::test]
async fn a_frame_of_the_most_a_lane_takes_is_heard_and_a_longer_one_ends_the_session() {
    let server = Server::start();
    for on_control in [true, false] {
        let (mut client, mut peer) = server.joined().await;
        let mut states = peer.connection.open_uni().await.unwrap().await.unwrap();
        let (stream, most) = if on_control {
            let around = json!({"t": ""}).to_string().len();
            let message = json!({"t": "x".repeat(MAX_CONTROL_FRAME - around)});
            peer.say(message.clone()).await;
            assert_eq!(client.control().await, message);
            (&mut peer.send, MAX_CONTROL_FRAME)
        } else {
            let payload = vec![7; MAX_STATE_FRAME - 5];
            states
                .write_all(&state_frame(0, 1, &payload))
                .await
                .unwrap();
            let SessionEvent::State(frame) = client.next().await else {
                panic!("expected a state frame");
            };
            assert!(*frame.payload == *payload);
            (&mut states, MAX_STATE_FRAME)
        };
        // Its length alone is enough.
        let length = u32::try_from(most + 1).unwrap().to_be_bytes();
        stream.write_all(&length).await.unwrap();
        assert!(client.end().await.is_some());
        timeout(PATIENCE, peer.connection.closed()).await.unwrap();
    }
}

#[tokio::test]
async fn a_session_whose_report_panics_ends_and_closes_its_connection() {
    let server = Server::start();
    let mut client = server.open_on(&Handle::current(), server.hash, |event| {
        assert!(
            !matches!(event, SessionEvent::Control(_)),
            "a report that breaks"
        );
    });
    let mut peer = server.accept().await;
    peer.say(joined()).await;
    assert!(client.end().await.is_some());
    timeout(PATIENCE, peer.connection.closed()).await.unwrap();
}

#[tokio::test]
async fn a_certificate_with_another_hash_is_refused() {
    let server = Server::start();
    let mut client = server.open([0xab; 32]);
    let incoming = timeout(PATIENCE, server.endpoint.accept()).await.unwrap();
    assert!(incoming.await.is_err());
    assert!(client.end().await.is_some());
}

#[tokio::test]
async fn a_room_the_server_does_not_know_ends_the_session() {
    let server = Server::start();
    let mut client = server.open(server.hash);
    server.request().await.not_found().await;
    assert!(client.end().await.is_some());
}

#[tokio::test]
async fn a_session_still_connecting_ends_as_soon_as_it_is_closed() {
    // A socket that never answers.
    let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let (events, mut heard) = mpsc::unbounded_channel();
    let session = open_room_session(
        &Handle::current(),
        format!("https://{}/r", silent.local_addr().unwrap()),
        "t".to_owned(),
        vec![[1; 32]],
        Box::new(move |event| {
            let _ = events.send(event);
        }),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = Instant::now();
    session.close();
    let end = timeout(PATIENCE, heard.recv()).await.unwrap();
    assert_eq!(end, Some(SessionEvent::End(None)));
    assert!(started.elapsed() < Duration::from_millis(500));
}

/// Hands out tickets for the server, and counts them.
struct Tickets {
    ticket: RoomTicket,
    given: Mutex<u32>,
}

impl ActivityRest for Tickets {
    fn list_activities(&self) -> RestFuture<Vec<ActivityCatalogItem>> {
        unimplemented!()
    }

    fn open_room(&self, _: &ChannelId, _: &str) -> RestFuture<OpenRoomResponse> {
        unimplemented!()
    }

    fn room_ticket(&self, room_id: &RoomId) -> RestFuture<RoomTicket> {
        assert_eq!(room_id.as_str(), "r1");
        *self.given.lock().unwrap() += 1;
        let ticket = self.ticket.clone();
        Box::pin(async move { Ok::<_, RestError>(ticket) })
    }

    fn end_room(&self, _: &RoomId) -> RestFuture<()> {
        unimplemented!()
    }
}

#[derive(Debug, PartialEq)]
enum Heard {
    State(u32),
    Reply(ActionReply),
    Status(RoomStatus),
}

struct View(mpsc::UnboundedSender<Heard>);

impl RoomViewSink for View {
    fn on_state(&self, frame: StateFrame) {
        let _ = self.0.send(Heard::State(frame.generation));
    }

    fn on_reply(&self, reply: ActionReply) {
        let _ = self.0.send(Heard::Reply(reply));
    }

    fn on_status(&self, state: RoomControllerState) {
        let _ = self.0.send(Heard::Status(state.status));
    }
}

/// A room joined with a session to `server`, and what gives its tickets.
fn room_on(server: &Server) -> (SessionStore, ActivityRoom, RoomTicket, Arc<Tickets>) {
    let hex: String = server.hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        certificate_hashes(std::slice::from_ref(&hex)),
        [server.hash]
    );
    let ticket: RoomTicket = serde_json::from_value(json!({
        "ticket": "t", "url": format!("https://{}/rooms/r1", server.address),
        "cert_hashes": [hex], "ttl_ms": 30000
    }))
    .unwrap();
    let rest = Arc::new(Tickets {
        ticket: ticket.clone(),
        given: Mutex::new(0),
    });
    let store = SessionStore::new(Arc::new(TokioDeps::new(Handle::current(), rest.clone())));
    let room: ActivityRoom = serde_json::from_value(json!({
        "id": "r1", "channel_id": "1", "activity_id": "uno", "creator": "1", "clients": [],
        "opened_at": 1
    }))
    .unwrap();
    store.sync_rooms(std::slice::from_ref(&room));
    (store, room, ticket, rest)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_view_that_panics_costs_neither_the_session_nor_the_other_views() {
    struct Panics;
    impl RoomViewSink for Panics {
        fn on_status(&self, state: RoomControllerState) {
            assert_ne!(state.status, RoomStatus::Joined, "a view that breaks");
        }
    }
    let server = Server::start();
    let (store, room, ticket, rest) = room_on(&server);
    let controller = store.join(room, ticket);
    let _panics = controller.attach(Box::new(Panics));
    let (sink, mut heard) = mpsc::unbounded_channel();
    let _view = controller.attach(Box::new(View(sink)));
    let mut next = async || timeout(PATIENCE, heard.recv()).await.unwrap().unwrap();
    assert_eq!(next().await, Heard::Status(RoomStatus::Connecting));
    let mut peer = server.accept().await;
    peer.say(joined()).await;
    assert_eq!(next().await, Heard::Status(RoomStatus::Joined));
    let mut states = peer.connection.open_uni().await.unwrap().await.unwrap();
    states.write_all(&state_frame(0, 1, b"{}")).await.unwrap();
    assert_eq!(next().await, Heard::State(1));
    assert_eq!(*rest.given.lock().unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_room_whose_connection_drops_is_joined_again_with_a_new_ticket() {
    let server = Server::start();
    let (store, room, ticket, rest) = room_on(&server);
    let controller = store.join(room.clone(), ticket);
    let (sink, mut heard) = mpsc::unbounded_channel();
    let view = controller.attach(Box::new(View(sink)));
    let mut next = async || timeout(PATIENCE, heard.recv()).await.unwrap().unwrap();
    assert_eq!(next().await, Heard::Status(RoomStatus::Connecting));

    let mut peer = server.accept().await;
    peer.say(joined()).await;
    assert_eq!(next().await, Heard::Status(RoomStatus::Joined));
    let mut states = peer.connection.open_uni().await.unwrap().await.unwrap();
    states.write_all(&state_frame(0, 1, b"{}")).await.unwrap();
    assert_eq!(next().await, Heard::State(1));

    for (reply, expected) in [
        (
            json!({"t": "ok", "id": 1, "generation": 2}),
            ActionReply::Ok {
                id: 41,
                generation: 2,
            },
        ),
        (
            json!({"t": "rejected", "id": 2, "reason": "not_your_turn"}),
            ActionReply::Rejected {
                id: 42,
                reason: "not_your_turn".to_owned(),
            },
        ),
    ] {
        let (ActionReply::Ok { id, .. } | ActionReply::Rejected { id, .. }) = expected;
        let sent = controller.send_action(view.view_id(), id, json!({"type": "sit"}));
        assert_eq!(sent, ActionSendResult::Sent);
        assert_eq!(peer.control().await.unwrap()["id"], reply["id"]);
        peer.say(reply).await;
        assert_eq!(next().await, Heard::Reply(expected));
    }

    // Dropped with an action on its way.
    let sent = controller.send_action(view.view_id(), 43, json!({"type": "sit"}));
    assert_eq!(sent, ActionSendResult::Sent);
    assert!(peer.control().await.is_some());
    let dropped = Instant::now();
    peer.connection.close(VarInt::from_u32(1), b"");
    assert_eq!(
        next().await,
        Heard::Reply(ActionReply::Rejected {
            id: 43,
            reason: "not_connected".to_owned()
        })
    );
    assert_eq!(next().await, Heard::Status(RoomStatus::Reconnecting));
    let mut peer = server.accept().await;
    let took = dropped.elapsed();
    assert!(took >= Duration::from_secs(1), "{took:?}");
    assert_eq!(*rest.given.lock().unwrap(), 1);
    peer.say(joined()).await;
    assert_eq!(next().await, Heard::Status(RoomStatus::Joined));

    store.release(&room.id);
    assert_eq!(peer.control().await.unwrap(), json!({"t": "leave"}));
}
