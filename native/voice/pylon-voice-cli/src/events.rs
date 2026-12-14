// The backend's event socket, owned by a task of its own. The task keeps the heartbeat (op 1 on
// the period op 15 names, each acknowledged by op 11 before the next is due), sends what the
// session hands it, and forwards every other frame to the session. The backend closes a socket
// that has sent nothing for 15 s, so the heartbeat never waits on what the session's loop is
// doing: a dial to an unreachable voice node, a device that takes its time.
//
// A frame that has arrived is read before a heartbeat that is due is judged: an acknowledgement
// waiting in the socket is never mistaken for one that never came.

use std::{collections::VecDeque, time::Duration};

use pylon_voice_signal::events::{self, EventFrame, Identified, op};
use tokio::{
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        oneshot,
    },
    time::{Instant, Interval, MissedTickBehavior, interval_at},
};
use tracing::{debug, warn};

use crate::net::{self, Incoming, Ws};

/// What the event socket brings the session.
#[derive(Debug)]
pub enum Received {
    /// A frame, the heartbeat's acknowledgements excepted.
    Frame(EventFrame),
    /// The socket closed, with the backend's code and reason if it sent them.
    Closed(Option<(u16, String)>),
    /// The socket failed: a read or a heartbeat's send failed, or a heartbeat went
    /// unacknowledged. Nothing more comes.
    Failed(String),
}

enum Order {
    Send(String, oneshot::Sender<Result<(), String>>),
    Close(Duration, oneshot::Sender<()>),
}

/// The session's end of the event socket's task.
pub struct EventSocket {
    orders: UnboundedSender<Order>,
    received: UnboundedReceiver<Received>,
    /// What was taken from `received` while looking for why the task ended, still to be
    /// delivered, in order.
    backlog: VecDeque<Received>,
}

impl EventSocket {
    /// Hands `socket` to a task of its own on the current runtime.
    pub fn start(socket: Ws) -> EventSocket {
        let (orders, orders_rx) = unbounded_channel();
        let (received_tx, received) = unbounded_channel();
        tokio::spawn(run(socket, orders_rx, received_tx));
        EventSocket {
            orders,
            received,
            backlog: VecDeque::new(),
        }
    }

    /// Sends a text frame within `net::SEND_TIMEOUT`. When the task has ended, the error says why
    /// (the backend's close code and reason, or what failed), not only that it is closed.
    pub async fn send(&mut self, text: String) -> Result<(), String> {
        let (done, outcome) = oneshot::channel();
        if self.orders.send(Order::Send(text, done)).is_err() {
            return Err(self.why_ended());
        }
        match outcome.await {
            Ok(outcome) => outcome,
            Err(_) => Err(self.why_ended()),
        }
    }

    /// Why the task ended, from the close or failure it left among what it brought. Everything it
    /// brought stays to be received, in order.
    fn why_ended(&mut self) -> String {
        while let Ok(received) = self.received.try_recv() {
            self.backlog.push_back(received);
        }
        self.backlog
            .iter()
            .find_map(ended_because)
            .unwrap_or_else(|| "event socket: closed".into())
    }

    /// The next thing the socket brings. Cancel safe: nothing is lost when the call is dropped.
    pub async fn receive(&mut self) -> Received {
        if let Some(received) = self.backlog.pop_front() {
            return received;
        }
        self.received
            .recv()
            .await
            .unwrap_or_else(|| Received::Failed("event socket: its task is gone".into()))
    }

    /// Closes the socket with a plain close frame and waits up to `wait` for the backend's.
    pub async fn close(&mut self, wait: Duration) {
        let (done, closed) = oneshot::channel();
        if self.orders.send(Order::Close(wait, done)).is_ok() {
            let _ = closed.await;
        }
    }
}

/// The heartbeat's state: its period once op 15 named it, whether a beat waits for its
/// acknowledgement, and the last dispatch's seq for the next beat.
#[derive(Debug, Default)]
pub struct Heartbeat {
    awaiting_ack: bool,
    last_seq: Option<u64>,
}

/// What a heartbeat that is due calls for.
#[derive(Debug, PartialEq, Eq)]
pub enum Beat {
    /// Op 1 with this seq.
    Send(Option<u64>),
    /// The beat before was never acknowledged: the link is dead.
    Dead,
}

impl Heartbeat {
    /// A frame came in. False for an acknowledgement, which goes no further.
    pub fn seen(&mut self, frame: &EventFrame) -> bool {
        match frame.op {
            op::HEARTBEAT_ACK => {
                self.awaiting_ack = false;
                false
            }
            op::DISPATCH => {
                if frame.seq.is_some() {
                    self.last_seq = frame.seq;
                }
                true
            }
            _ => true,
        }
    }

    /// A beat is due.
    pub fn due(&mut self) -> Beat {
        if std::mem::replace(&mut self.awaiting_ack, true) {
            return Beat::Dead;
        }
        Beat::Send(self.last_seq)
    }
}

/// Why a task that brought `received` ended, if that was what it was.
fn ended_because(received: &Received) -> Option<String> {
    match received {
        Received::Frame(_) => None,
        Received::Closed(Some((code, reason))) => Some(format!(
            "event socket: closed by the backend ({code} {reason})"
        )),
        Received::Closed(None) => Some("event socket: closed".into()),
        Received::Failed(error) => Some(error.clone()),
    }
}

/// What the task makes of a send's outcome: it tells the session that sent, or, when that one
/// stopped waiting, tells it by what it receives. False when the socket can no longer be used: a
/// send that failed or timed out means the peer is not taking data, so every later write would
/// wait out its own timeout; the task ends so that nothing waits again.
fn settle_send(
    outcome: Result<(), String>,
    done: oneshot::Sender<Result<(), String>>,
    received: &UnboundedSender<Received>,
) -> bool {
    let failed = outcome.is_err();
    if let Err(Err(error)) = done.send(outcome) {
        let _ = received.send(Received::Failed(error));
    }
    !failed
}

/// The shortest and longest heartbeat period taken from the backend.
const PERIOD_RANGE: std::ops::RangeInclusive<u64> = 1_000..=300_000;

/// The heartbeat's period from op 15, within `PERIOD_RANGE`.
fn period(frame: &EventFrame) -> Option<Duration> {
    let identified: Identified = serde_json::from_value(frame.data.clone()).ok()?;
    let ms = identified
        .heartbeat_interval_ms
        .clamp(*PERIOD_RANGE.start(), *PERIOD_RANGE.end());
    Some(Duration::from_millis(ms))
}

async fn run(
    mut socket: Ws,
    mut orders: UnboundedReceiver<Order>,
    received: UnboundedSender<Received>,
) {
    let mut heartbeat = Heartbeat::default();
    let mut ticks: Option<Interval> = None;
    loop {
        tokio::select! {
            biased;
            order = orders.recv() => match order {
                // The session let go of the socket: it goes with the task.
                None => return,
                Some(Order::Send(text, done)) => {
                    let outcome = net::send_text(&mut socket, text).await;
                    if !settle_send(outcome, done, &received) {
                        return;
                    }
                }
                Some(Order::Close(wait, done)) => {
                    net::close(&mut socket, wait).await;
                    let _ = done.send(());
                    return;
                }
            },
            // Before the tick: an acknowledgement that has arrived is counted first.
            incoming = net::receive(&mut socket) => {
                let text = match incoming {
                    Ok(Incoming::Text(text)) => text,
                    Ok(Incoming::Closed(close)) => {
                        let _ = received.send(Received::Closed(close));
                        return;
                    }
                    Err(error) => {
                        let _ = received.send(Received::Failed(error));
                        return;
                    }
                };
                let frame = match EventFrame::parse(&text) {
                    Ok(frame) => frame,
                    Err(error) => {
                        warn!("event socket frame does not read: {error}");
                        continue;
                    }
                };
                if frame.op == op::IDENTIFIED
                    && let Some(period) = period(&frame)
                {
                    let Some(first) = Instant::now().checked_add(period) else {
                        let _ = received.send(Received::Failed(
                            "event socket: the heartbeat period is out of range".into(),
                        ));
                        return;
                    };
                    let mut interval = interval_at(first, period);
                    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
                    ticks = Some(interval);
                }
                if heartbeat.seen(&frame) && received.send(Received::Frame(frame)).is_err() {
                    return;
                }
            }
            () = tick(&mut ticks) => match heartbeat.due() {
                Beat::Dead => {
                    let _ = received.send(Received::Failed(
                        "event socket: heartbeat not acknowledged".into(),
                    ));
                    return;
                }
                Beat::Send(seq) => {
                    debug!(?seq, "heartbeat");
                    if let Err(error) = net::send_text(&mut socket, events::heartbeat(seq)).await {
                        let _ = received.send(Received::Failed(error));
                        return;
                    }
                }
            },
        }
    }
}

async fn tick(ticks: &mut Option<Interval>) {
    match ticks {
        Some(ticks) => {
            ticks.tick().await;
        }
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn frame(value: serde_json::Value) -> EventFrame {
        EventFrame::parse(&value.to_string()).unwrap()
    }

    #[test]
    fn a_beat_is_sent_with_the_last_seq_and_one_unacknowledged_when_the_next_is_due_is_a_dead_link()
    {
        let mut heartbeat = Heartbeat::default();
        assert_eq!(heartbeat.due(), Beat::Send(None));
        let ack = frame(json!({ "op": op::HEARTBEAT_ACK, "data": null }));
        assert!(!heartbeat.seen(&ack), "an acknowledgement goes no further");
        let dispatch =
            frame(json!({ "op": op::DISPATCH, "event": "TypingStart", "data": {}, "seq": 7 }));
        assert!(heartbeat.seen(&dispatch));
        assert_eq!(heartbeat.due(), Beat::Send(Some(7)));
        assert_eq!(heartbeat.due(), Beat::Dead);
    }

    fn identified(ms: u64) -> serde_json::Value {
        json!({ "op": op::IDENTIFIED, "data": { "session_id": "1", "resumed": false, "heartbeat_interval_ms": ms } })
    }

    #[test]
    fn the_period_is_op_15s_and_never_under_a_second() {
        assert_eq!(
            period(&frame(identified(10_000))),
            Some(Duration::from_secs(10))
        );
        assert_eq!(period(&frame(identified(10))), Some(Duration::from_secs(1)));
    }

    /// An event socket over a loopback connection, with the backend's end for the test.
    async fn pair() -> (EventSocket, Ws) {
        use tokio_tungstenite::{MaybeTlsStream, accept_async, client_async};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let backend = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            accept_async(MaybeTlsStream::Plain(stream)).await.unwrap()
        });
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (client, _) = client_async(format!("ws://{addr}/"), MaybeTlsStream::Plain(stream))
            .await
            .unwrap();
        (EventSocket::start(client), backend.await.unwrap())
    }

    /// The heartbeats and their acknowledgements go on while the session awaits something else
    /// for several periods, as it awaits a dial to a voice node that does not answer.
    #[tokio::test]
    async fn the_heartbeat_goes_on_while_the_session_awaits_something_else() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let (mut events, mut backend) = pair().await;
        backend
            .send(Message::text(identified(1_000).to_string()))
            .await
            .unwrap();
        // The backend acknowledges every beat at once, and counts them.
        let counting = tokio::spawn(async move {
            let mut beats = 0;
            while let Some(Ok(message)) = backend.next().await {
                if let Message::Text(text) = message
                    && text.contains(&format!("\"op\":{}", op::HEARTBEAT))
                {
                    beats += 1;
                    let ack = json!({ "op": op::HEARTBEAT_ACK, "data": null }).to_string();
                    if backend.send(Message::text(ack)).await.is_err() {
                        break;
                    }
                    if beats == 3 {
                        break;
                    }
                }
            }
            (beats, backend)
        });
        // The session sees op 15, then is busy elsewhere for three and a half periods.
        assert!(
            matches!(events.receive().await, Received::Frame(frame) if frame.op == op::IDENTIFIED)
        );
        tokio::time::sleep(Duration::from_millis(3_500)).await;
        let (beats, _backend) = counting.await.unwrap();
        assert_eq!(beats, 3);
        // Nothing failed meanwhile: no acknowledgement was mistaken for a missing one.
        assert!(
            tokio::time::timeout(Duration::from_millis(10), events.receive())
                .await
                .is_err()
        );
    }

    #[test]
    fn an_absurd_period_is_held_within_a_second_and_five_minutes() {
        assert_eq!(
            period(&frame(identified(u64::MAX))),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            period(&frame(identified(301_000))),
            Some(Duration::from_secs(300))
        );
        assert_eq!(period(&frame(identified(0))), Some(Duration::from_secs(1)));
        // Whatever it clamps to, an instant can be taken that far ahead.
        assert!(
            Instant::now()
                .checked_add(period(&frame(identified(u64::MAX))).unwrap())
                .is_some()
        );
    }

    #[test]
    fn a_send_that_failed_or_timed_out_is_told_and_ends_the_task_whoever_is_waiting() {
        let (received_tx, mut received) = unbounded_channel();
        // Sent: the task goes on.
        let (done, mut outcome) = oneshot::channel();
        assert!(settle_send(Ok(()), done, &received_tx));
        assert_eq!(outcome.try_recv(), Ok(Ok(())));
        // Failed, the session waiting: it is told by the send's own result.
        let (done, mut outcome) = oneshot::channel();
        assert!(!settle_send(
            Err("socket write: broken".into()),
            done,
            &received_tx
        ));
        assert_eq!(outcome.try_recv(), Ok(Err("socket write: broken".into())));
        assert!(received.try_recv().is_err());
        // Failed, the session no longer waiting: it is told by what it receives.
        let (done, outcome) = oneshot::channel();
        drop(outcome);
        assert!(!settle_send(
            Err("socket write: not taken".into()),
            done,
            &received_tx
        ));
        assert!(matches!(
            received.try_recv(),
            Ok(Received::Failed(error)) if error == "socket write: not taken"
        ));
    }

    /// The backend's close frame with `code` and `reason`.
    fn close_frame(code: u16, reason: &str) -> tokio_tungstenite::tungstenite::Message {
        use tokio_tungstenite::tungstenite::{
            Message,
            protocol::{CloseFrame, frame::coding::CloseCode},
        };
        Message::Close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: reason.into(),
        }))
    }

    #[tokio::test]
    async fn a_send_after_the_backend_closed_says_why_and_what_came_before_the_close_is_still_received()
     {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        let (mut events, mut backend) = pair().await;
        let dispatch =
            json!({ "op": op::DISPATCH, "event": "TypingStart", "data": {}, "seq": 1 }).to_string();
        backend.send(Message::text(dispatch)).await.unwrap();
        backend
            .send(close_frame(4003, "not allowed"))
            .await
            .unwrap();
        // The task reads both and ends, before the session looks.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let error = events.send("{}".into()).await.unwrap_err();
        assert!(
            error.contains("4003") && error.contains("not allowed"),
            "{error}"
        );
        // Said again, and nothing was taken from what the session has yet to read.
        assert_eq!(events.send("{}".into()).await.unwrap_err(), error);
        assert!(
            matches!(events.receive().await, Received::Frame(frame) if frame.op == op::DISPATCH)
        );
        assert!(matches!(
            events.receive().await,
            Received::Closed(Some((4003, reason))) if reason == "not allowed"
        ));
    }

    /// A failed heartbeat is the reason too.
    #[test]
    fn what_ended_the_task_is_the_close_or_the_failure_and_never_a_frame() {
        let frame = frame(json!({ "op": op::DISPATCH, "data": {} }));
        assert_eq!(ended_because(&Received::Frame(frame)), None);
        assert_eq!(
            ended_because(&Received::Failed("socket write: broken".into())).as_deref(),
            Some("socket write: broken")
        );
        assert_eq!(
            ended_because(&Received::Closed(None)).as_deref(),
            Some("event socket: closed")
        );
    }

    /// A frame that cannot be written out within the timeout leaves the socket part way through
    /// it: the task ends then, and the send after it and the close do not each wait their own
    /// timeout. (Takes the five seconds of the send's timeout.) Not on Windows: its loopback
    /// takes a frame of any size into the socket's buffers at once, so a send to a backend that
    /// never reads does not time out there; what the task does with a failed send is the same
    /// code on both and has its own test above.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_send_that_times_out_ends_the_task_so_nothing_after_it_waits_again() {
        let (mut events, _backend) = pair().await;
        // The backend never reads: a frame of this size cannot be taken by the socket's buffers.
        let started = std::time::Instant::now();
        let error = events.send("x".repeat(256 << 20)).await.unwrap_err();
        assert!(error.contains("not taken"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(8));
        let again = std::time::Instant::now();
        assert!(events.send("{}".into()).await.is_err());
        events.close(Duration::from_secs(5)).await;
        assert!(
            again.elapsed() < Duration::from_secs(1),
            "waited {:?}",
            again.elapsed()
        );
    }
}
