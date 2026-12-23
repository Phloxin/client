// A stream's lease with the backend: asked for, held and given back over the event socket.
//
// The backend answers an op 8 with the stream's key (op 12) or refuses it (op 0), each echoing the
// request's nonce, and nothing replays either after the event socket was lost. So an answer finds
// its request by nonce alone, and a key that comes when nothing waits for it any more is given back
// at once: until its end, or 30 s if it was never published, the backend counts it as our stream.
//
// No I/O: what is to go out collects here until the event socket takes it. An op 11 waits there
// for as long as the socket is down; an op 8 nobody wants any more is taken out again.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use pylon_voice_signal::{
    Snowflake, StreamKey,
    events::{self, ALREADY_STREAMING, ErrorData, EventFrame, StreamCreated, op},
};
use tracing::{debug, info, warn};

/// How long an op 8 may take to be answered.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// A lease has to have its first source within 30 s. One older than this is not relied on.
pub const USE_WITHIN: Duration = Duration::from_secs(25);
/// The waits before an op 8 refused because our old stream still counts as live is sent again.
const RETRIES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// A frame for the event socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamRequest {
    /// Op 8.
    Create { channel: Snowflake, nonce: String },
    /// Op 11.
    End(StreamKey),
}

impl StreamRequest {
    pub fn frame(&self) -> String {
        match self {
            StreamRequest::Create { channel, nonce } => events::create_stream(channel, nonce),
            StreamRequest::End(key) => events::end_stream(key),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    None,
    Asked {
        nonce: String,
        until: Instant,
    },
    /// Refused while our old stream still counted as live: asked again at `at`.
    Waiting {
        at: Instant,
    },
    Held {
        key: StreamKey,
        since: Instant,
    },
}

/// What came of an op 8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Granted,
    /// Refused, or never answered: why.
    Refused(String),
}

#[derive(Debug)]
pub struct Lease {
    state: State,
    channel: Option<Snowflake>,
    /// The waits left for a refusal by our own old stream.
    retries: VecDeque<Duration>,
    nonces: u64,
    out: VecDeque<StreamRequest>,
}

impl Default for Lease {
    fn default() -> Self {
        Self {
            state: State::None,
            channel: None,
            retries: VecDeque::new(),
            nonces: 0,
            out: VecDeque::new(),
        }
    }
}

impl Lease {
    /// Asks for a stream in `channel`. `again` when an old stream of ours was just given back: the
    /// backend may still count it for a moment.
    pub fn ask(&mut self, channel: &Snowflake, again: bool, now: Instant) {
        self.give_back();
        self.channel = Some(channel.clone());
        self.retries = if again {
            RETRIES.into()
        } else {
            VecDeque::new()
        };
        self.send(now);
    }

    fn send(&mut self, now: Instant) {
        let Some(channel) = self.channel.clone() else {
            return;
        };
        self.nonces += 1;
        let nonce = format!("s-{}", self.nonces);
        self.state = State::Asked {
            nonce: nonce.clone(),
            until: now + ANSWER_LIMIT,
        };
        self.out.push_back(StreamRequest::Create { channel, nonce });
    }

    pub fn is_idle(&self) -> bool {
        self.state == State::None
    }

    pub fn key(&self) -> Option<&StreamKey> {
        match &self.state {
            State::Held { key, .. } => Some(key),
            _ => None,
        }
    }

    /// Whether the lease is held and too old to be published with, if it has not been.
    pub fn is_stale(&self, now: Instant) -> bool {
        matches!(self.state, State::Held { since, .. } if now >= since + USE_WITHIN)
    }

    /// Ends whatever there is: a held lease with an op 11, one still asked for once its answer
    /// comes.
    pub fn give_back(&mut self) {
        if let State::Held { key, .. } = &self.state {
            info!(stream_key = %key, "giving our stream back (op 11)");
            self.out.push_back(StreamRequest::End(key.clone()));
        }
        self.forget();
    }

    /// The backend took the lease away itself: nothing is given back.
    pub fn forget(&mut self) {
        self.state = State::None;
        self.out
            .retain(|request| !matches!(request, StreamRequest::Create { .. }));
    }

    /// What is to go out on the event socket, in order. To be asked only while it is up.
    pub fn take_requests(&mut self) -> Vec<StreamRequest> {
        self.out.drain(..).collect()
    }

    /// `request` could not be sent, and nothing after it was: it goes out first the next time.
    /// Several are put back last one first.
    pub fn put_back(&mut self, request: StreamRequest) {
        let wanted = match (&request, &self.state) {
            (StreamRequest::End(_), _) => true,
            (StreamRequest::Create { nonce, .. }, State::Asked { nonce: asked, .. }) => {
                nonce == asked
            }
            _ => false,
        };
        if wanted {
            self.out.push_front(request);
        }
    }

    /// A frame of the event socket. `None` when it is not about a stream of our own; else what
    /// came of the op 8 waiting, if this answers it.
    pub fn answer(&mut self, frame: &EventFrame, now: Instant) -> Option<Option<Answer>> {
        let waiting = matches!(
            (&self.state, &frame.nonce),
            (State::Asked { nonce, .. }, Some(answered)) if nonce == answered
        );
        match frame.op {
            op::STREAM_CREATED => {
                let key = match serde_json::from_value::<StreamCreated>(frame.data.clone()) {
                    Ok(created) => created.stream_key,
                    Err(error) => {
                        warn!("op 12 does not read: {error}");
                        return Some(None);
                    }
                };
                if waiting {
                    info!(stream_key = %key, "our stream was granted");
                    self.state = State::Held { key, since: now };
                    return Some(Some(Answer::Granted));
                }
                info!(stream_key = %key, "a stream granted that nothing waits for: giving it back");
                self.out.push_back(StreamRequest::End(key));
                Some(None)
            }
            op::ERROR => {
                let error = serde_json::from_value::<ErrorData>(frame.data.clone()).ok();
                if waiting {
                    let (code, message) = error
                        .map(|error| (error.code, error.message))
                        .unwrap_or_default();
                    return Some(self.refused(&code, message, now));
                }
                // The end of a stream the backend had ended before, or the refusal of an op 8
                // nobody waits for any more.
                let ours = error.as_ref().is_some_and(|error| {
                    matches!(error.op, Some(op::END_STREAM | op::CREATE_STREAM))
                });
                if ours {
                    debug!(error = %frame.data, "a stream request refused that nothing waits for");
                }
                ours.then_some(None)
            }
            _ => None,
        }
    }

    fn refused(&mut self, code: &str, message: String, now: Instant) -> Option<Answer> {
        if code == ALREADY_STREAMING
            && let Some(wait) = self.retries.pop_front()
        {
            info!(?wait, "our old stream still counts as live: asking again");
            self.state = State::Waiting { at: now + wait };
            return None;
        }
        warn!(code, message, "our stream was refused");
        self.state = State::None;
        Some(Answer::Refused(if message.is_empty() {
            "the server refused the share".into()
        } else {
            message
        }))
    }

    pub fn deadline(&self) -> Option<Instant> {
        match &self.state {
            State::Asked { until, .. } => Some(*until),
            State::Waiting { at } => Some(*at),
            State::None | State::Held { .. } => None,
        }
    }

    /// What the time brings: an op 8 sent again, or one given up.
    pub fn tick(&mut self, now: Instant) -> Option<Answer> {
        if self.deadline().is_none_or(|at| now < at) {
            return None;
        }
        if matches!(self.state, State::Waiting { .. }) {
            self.send(now);
            return None;
        }
        // The answer may still come: it is given back then.
        self.forget();
        Some(Answer::Refused(
            "the server did not answer the share's request".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn channel() -> Snowflake {
        Snowflake::parse("10").unwrap()
    }

    fn frame(value: serde_json::Value) -> EventFrame {
        serde_json::from_value(value).unwrap()
    }

    fn granted(nonce: &str, key: &str) -> EventFrame {
        frame(json!({ "op": 12, "data": { "stream_key": key }, "nonce": nonce }))
    }

    fn refused(op: u32, code: &str, nonce: Option<&str>) -> EventFrame {
        frame(json!({
            "op": 0, "nonce": nonce, "data": { "op": op, "code": code, "message": "no" }
        }))
    }

    fn create(nonce: &str) -> StreamRequest {
        StreamRequest::Create {
            channel: channel(),
            nonce: nonce.into(),
        }
    }

    fn end(key: &str) -> StreamRequest {
        StreamRequest::End(serde_json::from_value(json!(key)).unwrap())
    }

    #[test]
    fn a_lease_is_asked_for_held_and_given_back() {
        let now = Instant::now();
        let mut lease = Lease::default();
        lease.ask(&channel(), false, now);
        assert_eq!(lease.take_requests(), [create("s-1")]);
        assert_eq!(
            lease.answer(&granted("s-1", "k"), now),
            Some(Some(Answer::Granted))
        );
        assert_eq!(lease.key().unwrap().as_str(), "k");
        assert_eq!(lease.deadline(), None);
        assert!(!lease.is_stale(now + USE_WITHIN - Duration::from_millis(1)));
        assert!(lease.is_stale(now + USE_WITHIN));
        lease.give_back();
        assert_eq!(lease.take_requests(), [end("k")]);
        assert!(lease.is_idle());
    }

    #[test]
    fn a_grant_nothing_waits_for_is_given_back_and_never_taken_for_the_next_requests() {
        let now = Instant::now();
        let mut lease = Lease::default();
        lease.ask(&channel(), false, now);
        lease.take_requests();
        lease.give_back();
        lease.ask(&channel(), false, now);
        assert_eq!(lease.take_requests(), [create("s-2")]);
        assert_eq!(lease.answer(&granted("s-1", "old"), now), Some(None));
        assert_eq!(lease.take_requests(), [end("old")]);
        assert_eq!(lease.key(), None);
        assert_eq!(
            lease.answer(&granted("s-2", "new"), now),
            Some(Some(Answer::Granted))
        );
    }

    #[test]
    fn a_request_given_up_before_it_went_out_is_never_sent_but_an_end_is_kept_until_it_is() {
        let now = Instant::now();
        let mut lease = Lease::default();
        lease.ask(&channel(), false, now);
        lease.give_back();
        assert_eq!(lease.take_requests(), []);

        lease.ask(&channel(), false, now);
        let request = lease.take_requests().remove(0);
        lease.put_back(request.clone());
        assert_eq!(lease.take_requests(), std::slice::from_ref(&request));
        lease.answer(&granted("s-2", "k"), now);
        lease.ask(&channel(), true, now);
        let out = lease.take_requests();
        assert_eq!(out, [end("k"), create("s-3")]);
        for request in out.into_iter().rev() {
            lease.put_back(request);
        }
        lease.put_back(request);
        assert_eq!(
            lease.take_requests(),
            [end("k"), create("s-3")],
            "the older request nobody waits for is dropped"
        );
    }

    #[test]
    fn no_answer_within_ten_seconds_ends_the_request_and_a_late_one_is_given_back() {
        let now = Instant::now();
        let mut lease = Lease::default();
        lease.ask(&channel(), false, now);
        lease.take_requests();
        let until = lease.deadline().unwrap();
        assert_eq!(until, now + ANSWER_LIMIT);
        assert_eq!(lease.tick(until - Duration::from_millis(1)), None);
        assert!(matches!(lease.tick(until), Some(Answer::Refused(_))));
        assert_eq!(lease.deadline(), None);
        assert_eq!(lease.answer(&granted("s-1", "late"), until), Some(None));
        assert_eq!(lease.take_requests(), [end("late")]);
    }

    #[test]
    fn a_refusal_ends_it_with_its_text_but_for_our_own_old_stream_after_one_was_given_back() {
        let now = Instant::now();
        let already = |nonce: &str| refused(8, "already_streaming", Some(nonce));
        let mut first = Lease::default();
        first.ask(&channel(), false, now);
        assert_eq!(
            first.answer(&already("s-1"), now),
            Some(Some(Answer::Refused("no".into())))
        );

        let mut again = Lease::default();
        again.ask(&channel(), true, now);
        again.take_requests();
        let mut at = now;
        for (nonce, wait) in [(1, 1), (2, 2), (3, 4)] {
            assert_eq!(
                again.answer(&already(&format!("s-{nonce}")), at),
                Some(None)
            );
            let due = again.deadline().unwrap();
            assert_eq!(due, at + Duration::from_secs(wait));
            assert_eq!(again.tick(due), None);
            assert_eq!(again.take_requests(), [create(&format!("s-{}", nonce + 1))]);
            at = due;
        }
        assert_eq!(
            again.answer(&already("s-4"), at),
            Some(Some(Answer::Refused("no".into()))),
            "after three it is the refusal"
        );
        // Any other refusal is not waited out.
        again.ask(&channel(), true, at);
        assert_eq!(
            again.answer(&refused(8, "missing_permission", Some("s-5")), at),
            Some(Some(Answer::Refused("no".into())))
        );
    }

    #[test]
    fn only_frames_about_our_own_streams_are_taken() {
        let now = Instant::now();
        let mut lease = Lease::default();
        lease.ask(&channel(), false, now);
        let gone = refused(11, "stream_not_found", None);
        assert_eq!(
            lease.answer(&gone, now),
            Some(None),
            "ended before our op 11"
        );
        assert_eq!(
            lease.answer(&refused(9, "own_stream", Some("c-3")), now),
            None
        );
        let watching = json!({ "op": 13, "data": { "stream_key": "k" }, "nonce": "c-4" });
        assert_eq!(lease.answer(&frame(watching), now), None);
        assert!(lease.deadline().is_some(), "ours still waits");
    }
}
