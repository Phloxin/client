//! One room session (docs/API.md "Room session"): a WebTransport session, the control stream this
//! side opens and joins on, the state stream the server opens after `joined`, and datagrams both
//! ways. It never retries; the session store owns that.

use std::{
    io,
    pin::pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use pylon_activities_api::{
    StateFrame,
    frames::{
        FrameReader, decode_control, decode_datagram, encode_control, encode_datagram,
        is_newer_seq, parse_state_frame,
    },
};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::JoinSet,
};
use wtransport::{
    ClientConfig, Connection, Endpoint, RecvStream, SendStream, VarInt, config::IpBindConfig,
    endpoint::endpoint_side::Client, error::ConnectionError, tls::Sha256Digest,
};

/// How long a `leave` gets to reach the server before the session is closed from this side.
pub const LEAVE_TIMEOUT: Duration = Duration::from_millis(1000);

/// The most a control frame body from the server may hold. The server has no limit of its own; its
/// longest frame lists the room's clients, and this has space for tens of thousands.
pub const MAX_CONTROL_FRAME: usize = 1024 * 1024;

/// The most a state frame body may hold. The server has no limit of its own here either; the
/// largest state an activity can reach is a full whiteboard's, a little over 3 MiB.
pub const MAX_STATE_FRAME: usize = 16 * 1024 * 1024;

/// The SHA-256 of a certificate the room endpoint may present.
pub type CertHash = [u8; 32];

/// What a session reports.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// A control frame.
    Control(Map<String, Value>),
    State(StateFrame),
    /// A datagram's payload, newer than the last one reported.
    Volatile(Vec<u8>),
    /// The session is over, with what went wrong if anything did. Comes once and last.
    End(Option<String>),
}

/// Where a session reports. Called from the session's tasks, never from within a call to the
/// session or to what opened it; must return at once.
pub type SessionEvents = Box<dyn Fn(SessionEvent) + Send + Sync>;

/// An open session, as the store uses it. No call blocks or reports an event before it returns.
/// Dropping it closes it, unless it is leaving.
pub trait RoomSession: Send + Sync {
    /// Sends an encoded control frame, in order behind the ones before it.
    fn send(&self, frame: Vec<u8>);
    /// Sends a datagram payload. Lossy: dropped when it cannot go now.
    fn send_datagram(&self, payload: &[u8]);
    /// Leaves the room at once. The session closes once the server has closed it, or after a
    /// moment.
    fn leave(&self);
    /// Closes the session without leaving: the server keeps this client's place for a while.
    fn close(&self);
}

/// How far a session has been told to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stop {
    Run,
    Leave,
    Close,
}

enum Outgoing {
    Frame(Vec<u8>),
    Finish,
}

/// The connection while there is one, and the seq of the last datagram sent on it.
type DatagramLane = Arc<Mutex<Option<(Connection, u32)>>>;

fn lock(lane: &DatagramLane) -> MutexGuard<'_, Option<(Connection, u32)>> {
    lane.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A room session over WebTransport.
pub struct WebTransportSession {
    outgoing: mpsc::UnboundedSender<Outgoing>,
    datagrams: DatagramLane,
    stop: watch::Sender<Stop>,
}

/// Opens a session to `url` on `runtime` and joins with `ticket`. With `cert_hashes`, only a
/// certificate with one of them is accepted; without, the system's roots decide.
pub fn open_room_session(
    runtime: &Handle,
    url: String,
    ticket: String,
    cert_hashes: Vec<CertHash>,
    events: SessionEvents,
) -> WebTransportSession {
    let (outgoing, frames) = mpsc::unbounded_channel();
    let (stop, stopped) = watch::channel(Stop::Run);
    let datagrams = DatagramLane::default();
    let lane = datagrams.clone();
    runtime.spawn(async move {
        let mut ending = Ending {
            events: Arc::new(events),
            lane,
            error: Some("the session's task broke off".to_owned()),
        };
        let Ending { events, lane, .. } = &ending;
        let ended = run(&url, &ticket, cert_hashes, events, frames, stopped, lane).await;
        ending.error = ended.err();
    });
    WebTransportSession {
        outgoing,
        datagrams,
        stop,
    }
}

/// Ends the session as its task ends, however that comes about, a panic included.
struct Ending {
    events: Arc<SessionEvents>,
    lane: DatagramLane,
    error: Option<String>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        let connection = lock(&self.lane).take();
        if let Some((connection, _)) = connection {
            // Closed already, unless the task did not get to it.
            connection.close(VarInt::from_u32(0), b"");
        }
        (self.events)(SessionEvent::End(self.error.take()));
    }
}

impl WebTransportSession {
    /// Ends the session this far, if it was not already ending further.
    fn stop(&self, to: Stop) -> bool {
        self.stop.send_if_modified(|stop| {
            let further = to > *stop;
            if further {
                *stop = to;
            }
            further
        })
    }
}

impl RoomSession for WebTransportSession {
    fn send(&self, frame: Vec<u8>) {
        let _ = self.outgoing.send(Outgoing::Frame(frame));
    }

    fn send_datagram(&self, payload: &[u8]) {
        if let Some((connection, seq)) = &mut *lock(&self.datagrams) {
            *seq = seq.wrapping_add(1);
            let _ = connection.send_datagram(encode_datagram(*seq, payload));
        }
    }

    fn leave(&self) {
        #[derive(Serialize)]
        struct Leave {
            t: &'static str,
        }
        if !self.stop(Stop::Leave) {
            return;
        }
        if let Some(frame) = encode_control(&Leave { t: "leave" }) {
            self.send(frame);
        }
        let _ = self.outgoing.send(Outgoing::Finish);
    }

    fn close(&self) {
        self.stop(Stop::Close);
    }
}

impl Drop for WebTransportSession {
    fn drop(&mut self) {
        if *self.stop.borrow() == Stop::Run {
            self.close();
        }
    }
}

/// The session from connecting to its end. `Err` says what ended it other than either side
/// closing it.
async fn run(
    url: &str,
    ticket: &str,
    cert_hashes: Vec<CertHash>,
    events: &Arc<SessionEvents>,
    frames: mpsc::UnboundedReceiver<Outgoing>,
    mut stop: watch::Receiver<Stop>,
    lane: &DatagramLane,
) -> Result<(), String> {
    let opened = tokio::select! {
        biased;
        // Not in the room yet, so there is nothing to leave.
        _ = stop.wait_for(|stop| *stop != Stop::Run) => return Ok(()),
        opened = open(url, ticket, cert_hashes) => opened?,
    };
    // The endpoint is held as long as its connection.
    let (_endpoint, connection, send, recv) = opened;
    *lock(lane) = Some((connection.clone(), 0));

    let mut control = pin!(read_frames(recv, MAX_CONTROL_FRAME, |body| {
        if let Some(message) = decode_control(body) {
            events(SessionEvent::Control(message));
        }
    }));
    let mut control_ended = false;
    let mut states = JoinSet::new();
    let ended = tokio::select! {
        // The control stream first and the connection last: what the server said before it closed
        // is heard before the close is.
        biased;
        ended = &mut control => {
            control_ended = true;
            ended
        }
        ended = read_states(&connection, &mut states, events) => ended,
        () = read_datagrams(&connection, events) => Ok(()),
        ended = write_control(send, frames) => ended,
        () = stopped(&mut stop) => Ok(()),
        error = connection.closed() => Err(error.to_string()),
    };
    let closed = close_reason(&connection).await;
    // Frames that came with the close while something else was being reported are still in the
    // stream. On a closed connection, reading it to its end waits for nothing.
    if closed.is_some() && !control_ended {
        let _ = control.await;
    }
    // A lane that broke because the connection went knows less than the connection does.
    let ended = match closed {
        Some(ConnectionError::ApplicationClosed(close)) if close.code() == VarInt::from_u32(0) => {
            Ok(())
        }
        Some(error) => Err(error.to_string()),
        None => ended,
    };
    connection.close(VarInt::from_u32(0), b"");
    // Nothing is reported after the end.
    states.shutdown().await;
    ended
}

type Opened = (Endpoint<Client>, Connection, SendStream, RecvStream);

/// Connects, opens the control stream and sends the `join`.
async fn open(url: &str, ticket: &str, cert_hashes: Vec<CertHash>) -> Result<Opened, String> {
    #[derive(Serialize)]
    struct Join<'a> {
        t: &'static str,
        ticket: &'a str,
    }
    let text = |error: &dyn std::error::Error| error.to_string();
    // A machine without IPv6 cannot bind the socket that serves both.
    let endpoint = client(IpBindConfig::InAddrAnyDual, &cert_hashes)
        .or_else(|_| client(IpBindConfig::InAddrAnyV4, &cert_hashes))
        .map_err(|error| text(&error))?;
    let connection = endpoint.connect(url).await.map_err(|error| text(&error))?;
    let opening = connection.open_bi().await.map_err(|error| text(&error))?;
    let (mut send, recv) = opening.await.map_err(|error| text(&error))?;
    let join = encode_control(&Join { t: "join", ticket }).ok_or("the join does not serialize")?;
    send.write_all(&join).await.map_err(|error| text(&error))?;
    Ok((endpoint, connection, send, recv))
}

fn client(bind: IpBindConfig, cert_hashes: &[CertHash]) -> io::Result<Endpoint<Client>> {
    let config = ClientConfig::builder().with_bind_config(bind);
    let config = if cert_hashes.is_empty() {
        config.with_native_certs()
    } else {
        config.with_server_certificate_hashes(cert_hashes.iter().copied().map(Sha256Digest::new))
    };
    Endpoint::client(config.build())
}

/// Reports each frame body of a stream until it ends. One longer than `most` is an error as soon
/// as its length is known.
async fn read_frames(
    mut recv: RecvStream,
    most: usize,
    mut on_body: impl FnMut(&[u8]),
) -> Result<(), String> {
    let check = |length: usize| {
        if length > most {
            return Err(format!("a frame of {length} bytes, over the {most} taken"));
        }
        Ok(())
    };
    let mut frames = FrameReader::default();
    let mut chunk = vec![0; 16 * 1024];
    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(read)) => {
                for body in frames.push(&chunk[..read]) {
                    check(body.len())?;
                    on_body(&body);
                }
                check(frames.next_length().unwrap_or(0))?;
            }
            Ok(None) => return Ok(()),
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Reads every stream the server opens, each on its own. Returns when one breaks; one that just
/// ends is left at that.
async fn read_states(
    connection: &Connection,
    states: &mut JoinSet<Result<(), String>>,
    events: &Arc<SessionEvents>,
) -> Result<(), String> {
    loop {
        tokio::select! {
            stream = connection.accept_uni() => {
                let stream = stream.map_err(|error| error.to_string())?;
                let events = events.clone();
                states.spawn(read_frames(stream, MAX_STATE_FRAME, move |body| {
                    if let Some(frame) = parse_state_frame(body) {
                        events(SessionEvent::State(frame));
                    }
                }));
            }
            Some(ended) = states.join_next() => ended.map_err(|error| error.to_string())??,
        }
    }
}

/// Reports datagrams, dropping any not newer than the last one taken. Never returns: the end of
/// the connection is noticed elsewhere.
async fn read_datagrams(connection: &Connection, events: &Arc<SessionEvents>) {
    let mut last = None;
    while let Ok(datagram) = connection.receive_datagram().await {
        let Some((seq, payload)) = decode_datagram(&datagram) else {
            continue;
        };
        if is_newer_seq(last, seq) {
            last = Some(seq);
            events(SessionEvent::Volatile(payload.to_vec()));
        }
    }
    std::future::pending().await
}

/// Writes the outgoing control frames. Returns only when the stream breaks.
async fn write_control(
    mut send: SendStream,
    mut frames: mpsc::UnboundedReceiver<Outgoing>,
) -> Result<(), String> {
    while let Some(outgoing) = frames.recv().await {
        match outgoing {
            Outgoing::Frame(frame) => send
                .write_all(&frame)
                .await
                .map_err(|error| error.to_string())?,
            Outgoing::Finish => {
                let _ = send.finish().await;
                break;
            }
        }
    }
    std::future::pending().await
}

/// Until the session is told to close, or was told to leave and the server had its time.
async fn stopped(stop: &mut watch::Receiver<Stop>) {
    // An error means the session's handle is gone, which leaves the last thing it said.
    let _ = stop.wait_for(|stop| *stop != Stop::Run).await;
    if *stop.borrow() == Stop::Leave {
        tokio::select! {
            () = tokio::time::sleep(LEAVE_TIMEOUT) => {}
            Ok(_) = stop.wait_for(|stop| *stop == Stop::Close) => {}
        }
    }
}

/// Why the connection is closed, if it is.
async fn close_reason(connection: &Connection) -> Option<ConnectionError> {
    tokio::select! {
        biased;
        reason = connection.closed() => Some(reason),
        () = std::future::ready(()) => None,
    }
}
