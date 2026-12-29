// The call's end to end encryption: this client's member of the channel's MLS group, wired to the
// voice socket and the receiving session as the Electron client wires its E2EE worker
// (lib/e2ee/index.js): the node's Group events go in, its group requests go out with a Sync behind
// each so a refusal can be told apart, the per-sender keys it hands out go to the receiving
// session, and this client's sending key and whether media may flow go to the microphone, when it
// sends one. Keys never reach a log or stdout: only their sender and epoch are named.

use std::{
    collections::{BTreeMap, HashMap},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use pylon_voice_e2ee::{
    E2eeMember, EngineId, EngineKey, EngineKeyError, Fatal, Now, Output, ReceiveKey, SendingKey,
    Status, StatusKind,
};
use pylon_voice_signal::{GroupEvent, GroupParams, GroupRequest, Outcome, Ticket};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

/// A change to the keys the receiving session opens frames with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyChange {
    Set(ReceiveKey),
    Remove { sender: u64, epoch: u8 },
}

/// What the member's outputs ask of the session, in the order it decided them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send `{ "Group": request }`, with a Sync behind it.
    Send(GroupRequest),
    Key(KeyChange),
    /// This client's sending key changed, or (`None`) it sends under none now: the microphone's
    /// session takes it.
    SendingKey(Option<SendingKey>),
    /// Whether this client's media may flow: false from joining a channel until the Execute
    /// that brings it in, as the Electron client's worker holds it.
    MediaReady(bool),
    /// Frames are now sealed under a new key: video encoders should emit a keyframe immediately.
    SendKeyFrames,
    /// Encryption for the call is given up, so the call has to end.
    Fatal(Fatal),
}

/// The member's outputs as effects on this client.
pub fn route(outputs: Vec<Output>) -> Vec<Effect> {
    let mut effects = Vec::new();
    for output in outputs {
        match output {
            Output::Request(request) => effects.push(Effect::Send(request)),
            Output::SetKey(key) => {
                debug!(sender = key.sender, epoch = key.epoch, "receive key set");
                effects.push(Effect::Key(KeyChange::Set(key)));
            }
            Output::RemoveKey { sender, epoch } => {
                debug!(sender, epoch, "receive key removed");
                effects.push(Effect::Key(KeyChange::Remove { sender, epoch }));
            }
            Output::SendingKey(key) => {
                match &key {
                    Some(key) => info!(epoch = key.epoch, "sending key changed"),
                    None => info!("no sending key"),
                }
                effects.push(Effect::SendingKey(key));
            }
            Output::SendKeyFrames => {
                debug!("encryption key rotated: requesting video keyframes");
                effects.push(Effect::SendKeyFrames);
            }
            Output::MediaReady(ready) => {
                debug!(ready, "media ready");
                effects.push(Effect::MediaReady(ready));
            }
            Output::Fatal(fatal) => effects.push(Effect::Fatal(fatal)),
        }
    }
    effects
}

/// The time of an input, as the member takes it.
fn now() -> Now {
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    Now::new(Instant::now(), unix_secs)
}

/// The member, and the group requests still waiting on the Sync behind them.
pub struct Call {
    member: E2eeMember,
    pending: HashMap<Ticket, GroupRequest>,
    /// The status last printed.
    shown: Option<Status>,
    /// What the member has handed out and not taken back: every receive key, this client's
    /// sending key, and whether its media may flow. A new session's receiving session and
    /// microphone start from these, since the member keeps its group and keys across sessions
    /// and only hands out what changes.
    keys: BTreeMap<(u64, u8), ReceiveKey>,
    sending: Option<SendingKey>,
    media_ready: bool,
}

impl Call {
    pub fn new(client_id: u64) -> Self {
        Self {
            member: E2eeMember::new(client_id),
            pending: HashMap::new(),
            shown: None,
            keys: BTreeMap::new(),
            sending: None,
            media_ready: false,
        }
    }

    /// Keeps what the effects hand out.
    fn remember(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        for effect in &effects {
            match effect {
                Effect::Key(KeyChange::Set(key)) => {
                    self.keys.insert((key.sender, key.epoch), key.clone());
                }
                Effect::Key(KeyChange::Remove { sender, epoch }) => {
                    self.keys.remove(&(*sender, *epoch));
                }
                Effect::SendingKey(key) => self.sending = key.clone(),
                Effect::MediaReady(ready) => self.media_ready = *ready,
                Effect::Send(_) | Effect::SendKeyFrames | Effect::Fatal(_) => {}
            }
        }
        effects
    }

    pub fn media_ready(&self) -> bool {
        self.media_ready
    }

    pub fn status(&self) -> Status {
        self.member.status()
    }

    /// Every receive key in force, for a receiving session that opens after they were handed out.
    pub fn receive_keys(&self) -> Vec<KeyChange> {
        self.keys.values().cloned().map(KeyChange::Set).collect()
    }

    /// The sending key in force and whether media may flow, for a microphone made after they
    /// were handed out.
    pub fn sending(&self) -> (Option<SendingKey>, bool) {
        (self.sending.clone(), self.media_ready)
    }

    /// Joins the channel's group: after the session's first snapshot, or (`moved`) after a move to
    /// another channel.
    pub fn join(&mut self, params: Option<&GroupParams>, moved: bool) -> Vec<Effect> {
        let effects = route(self.member.join(params, moved, now()));
        self.remember(effects)
    }

    pub fn event(&mut self, event: &GroupEvent) -> Vec<Effect> {
        let effects = route(self.member.handle_event(event, now()));
        self.remember(effects)
    }

    /// The voice socket is down and the session waits to be resumed: the join's timers stop.
    pub fn detach(&mut self) -> Vec<Effect> {
        let effects = route(self.member.detach());
        self.remember(effects)
    }

    /// The detached session was resumed: a member still waiting for keys sends a fresh key
    /// package.
    pub fn resume(&mut self) -> Vec<Effect> {
        let effects = route(self.member.resume(now()));
        self.remember(effects)
    }

    /// The voice session ended and a new one will join: the group and its keys stay, and the
    /// group requests of the old session will never be answered.
    pub fn session_ended(&mut self) -> Vec<Effect> {
        self.pending.clear();
        let effects = route(self.member.session_ended());
        self.remember(effects)
    }

    /// A group request went out under `ticket`.
    pub fn sent(&mut self, ticket: Ticket, request: GroupRequest) {
        self.pending.insert(ticket, request);
    }

    /// A settled request, if it is one of the member's: `None` when it isn't. Only a refusal by
    /// the node counts against the join; a request lost with its socket is no refusal.
    pub fn settled(&mut self, ticket: Ticket, outcome: &Outcome) -> Option<Vec<Effect>> {
        let request = self.pending.remove(&ticket)?;
        let effects = match outcome {
            Outcome::Failed(error) => {
                warn!(%error, "group request refused");
                route(self.member.request_failed(
                    &request,
                    error.error.code,
                    &error.error.message,
                    now(),
                ))
            }
            _ => Vec::new(),
        };
        Some(self.remember(effects))
    }

    /// When `poll` should run next.
    pub fn deadline(&self) -> Option<Instant> {
        self.member.deadline()
    }

    pub fn poll(&mut self) -> Vec<Effect> {
        let effects = route(self.member.poll(now()));
        self.remember(effects)
    }

    /// A kid of its own, the sending key and a first counter for a native encoder: the
    /// microphone's session.
    pub fn register_engine(&mut self) -> Result<EngineKey, EngineKeyError> {
        self.member.register_engine()
    }

    /// The encoder is gone.
    pub fn release_engine(&mut self, engine: EngineId) {
        self.member.release_engine(engine);
    }

    /// Left voice: the group and every key go.
    pub fn leave(&mut self) {
        self.pending.clear();
        let _ = route(self.member.leave());
        self.keys.clear();
        self.sending = None;
        self.media_ready = false;
    }

    /// The member's status as a JSON line, when it changed since the last one.
    pub fn status_line(&mut self) -> Option<Value> {
        let status = self.member.status();
        if self.shown.as_ref() == Some(&status) {
            return None;
        }
        let line = status_line(&status);
        self.shown = Some(status);
        Some(line)
    }
}

fn status_kind(kind: StatusKind) -> &'static str {
    match kind {
        StatusKind::Idle => "idle",
        StatusKind::Joining => "joining",
        StatusKind::Keyed => "keyed",
        StatusKind::Ready => "ready",
        StatusKind::Failed => "failed",
    }
}

/// The status as the Electron client's `pylonE2ee.status` names it. Client ids are strings, as
/// everywhere on stdout, since a u64 above 2^53 does not survive a JSON number.
pub fn status_line(status: &Status) -> Value {
    json!({
        "event": "e2ee",
        "status": status_kind(status.kind),
        "fatal": status.fatal.map(|fatal| fatal.as_str()),
        "epoch": status.epoch,
        "call_code": status.call_code,
        "roster": status.roster.iter().map(u64::to_string).collect::<Vec<_>>(),
        "media_ready": status.media_ready,
    })
}

#[cfg(test)]
mod tests {
    use pylon_voice_e2ee::{FatalReason, KEY_LEN, SendingKey};

    use super::*;

    fn key(sender: u64, epoch: u8) -> ReceiveKey {
        ReceiveKey {
            sender,
            format: 1,
            epoch,
            key: [0x5a; KEY_LEN],
        }
    }

    #[test]
    fn requests_keys_and_a_fatal_failure_come_out_in_the_members_order() {
        let fatal = Fatal {
            reason: FatalReason::E2eeFailed,
            detail: "join timed out".into(),
        };
        let outputs = vec![
            Output::Request(GroupRequest::Ready { epoch: 4 }),
            Output::SetKey(key(7, 4)),
            Output::SendKeyFrames,
            Output::MediaReady(true),
            Output::RemoveKey {
                sender: 7,
                epoch: 3,
            },
            Output::Fatal(fatal.clone()),
        ];
        assert_eq!(
            route(outputs),
            vec![
                Effect::Send(GroupRequest::Ready { epoch: 4 }),
                Effect::Key(KeyChange::Set(key(7, 4))),
                Effect::SendKeyFrames,
                Effect::MediaReady(true),
                Effect::Key(KeyChange::Remove {
                    sender: 7,
                    epoch: 3
                }),
                Effect::Fatal(fatal),
            ]
        );
    }

    #[test]
    fn the_sending_key_and_its_loss_go_to_the_microphone_in_order() {
        let sending = SendingKey {
            format: 1,
            epoch: 2,
            key: [0x33; KEY_LEN],
        };
        assert_eq!(
            route(vec![
                Output::SendingKey(Some(sending.clone())),
                Output::SendKeyFrames,
                Output::SendingKey(None)
            ]),
            vec![
                Effect::SendingKey(Some(sending)),
                Effect::SendKeyFrames,
                Effect::SendingKey(None)
            ]
        );
    }

    #[test]
    fn an_engine_gets_no_key_before_the_call_is_keyed() {
        let mut call = Call::new(42);
        assert_eq!(
            call.register_engine().map(|key| key.kid),
            Err(EngineKeyError::NotSending)
        );
    }

    #[test]
    fn a_status_line_carries_no_key_and_names_ids_as_strings() {
        let status = Status {
            kind: StatusKind::Ready,
            fatal: None,
            epoch: Some(5),
            call_code: Some("12345 67890".into()),
            roster: vec![383_686_472_366_030_848, 2],
            media_ready: true,
        };
        assert_eq!(
            status_line(&status),
            json!({
                "event": "e2ee",
                "status": "ready",
                "fatal": null,
                "epoch": 5,
                "call_code": "12345 67890",
                "roster": ["383686472366030848", "2"],
                "media_ready": true,
            })
        );
    }

    #[test]
    fn the_status_is_printed_once_per_change() {
        let mut call = Call::new(42);
        let first = call.status_line().expect("the first status is printed");
        assert_eq!(first["status"], "idle");
        assert_eq!(call.status_line(), None);
        // Joining sends a key package and changes the status.
        let params = GroupParams {
            ciphersuite: 1,
            external_sender: String::new(),
            format: 1,
        };
        let effects = call.join(Some(&params), false);
        assert!(!effects.is_empty());
        assert!(call.status_line().is_some());
        assert_eq!(call.status_line(), None);
    }

    #[test]
    fn only_a_refusal_of_one_of_its_requests_reaches_the_member() {
        let mut matcher = pylon_voice_signal::RequestMatcher::default();
        let ours = matcher.sync().unwrap();
        let other = matcher.sync().unwrap();
        let mut call = Call::new(42);
        call.sent(
            ours,
            GroupRequest::KeyPackage {
                key_package: String::new(),
            },
        );
        assert_eq!(call.settled(other, &Outcome::Done), None);
        assert_eq!(call.settled(ours, &Outcome::Done), Some(Vec::new()));
        // Settled once: a second outcome for it is not the member's.
        assert_eq!(call.settled(ours, &Outcome::Done), None);
    }
}
