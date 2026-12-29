// This client's member of the channel's group, driven by the node's group events: the Electron
// worker's group protocol (worker.js, "Group protocol" and "Native encoder keys"), rule for rule.
//
// The node founds a group through one member (CreateGroup) and adds everyone else through a
// Welcome; it proposes each change, asks one member to commit it, sends the commit to the rest,
// waits for their Ready and then tells everyone to send under the new epoch (Execute). A member
// joins (and rejoins) by sending a key package. A join that fails on our side (a timeout, a
// commit, welcome or proposal we can't process, being removed) sends a fresh key package; after
// MAX_FAILED_JOINS in a row the call can't be encrypted, and the member gives up.
//
// Every Commit and Welcome is processed, whatever its epoch. The node never sends an event twice
// (its replay is sequence numbered), so one that can't be processed means this member and the
// group have parted. Events carry no group id, and a group founded again counts its epochs from
// the start: a low epoch can be the new group's.

use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pylon_e2ee::mls::MlsError;
use pylon_voice_signal::{ErrorCode, GroupEvent, GroupParams, GroupRequest};

use crate::{
    keys::Keyring,
    kids::{EngineKids, sending_key_hash},
    output::{EngineId, EngineKey, EngineKeyError, Fatal, FatalReason, Now, Output, SendingKey},
};

/// A client that isn't keyed this long after asking to join sends a fresh key package.
pub const JOIN_TIMEOUT: Duration = Duration::from_secs(15);
/// Failed joins in a row before giving up on the call.
pub const MAX_FAILED_JOINS: u32 = 3;
/// A key package refused as RateLimited is sent again after the node's refill interval.
pub const RATE_LIMIT_RETRY: Duration = Duration::from_secs(5);
/// How long an epoch stays decryptable after the Execute that replaced it.
pub const RETIRE_AFTER: Duration = Duration::from_secs(10);

/// The one timer about joining: the join timeout, or the wait before a rate limited key package
/// goes out again. Setting either replaces the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinTimer {
    Timeout,
    RateLimitRetry,
}

/// Where the member is, as the worker's status names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    /// Not in voice.
    Idle,
    /// In voice, waiting for a group.
    Joining,
    /// In the group, before the Execute of the epoch it joined.
    Keyed,
    /// In the group and media may flow.
    Ready,
    /// Encryption was given up.
    Failed,
}

/// The member's state for display: the call code and who can decrypt the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub kind: StatusKind,
    pub fatal: Option<FatalReason>,
    /// The group's epoch, once keyed.
    pub epoch: Option<u64>,
    /// The call code of that epoch, once keyed.
    pub call_code: Option<String>,
    /// Every client id that can decrypt the call, once keyed.
    pub roster: Vec<u64>,
    pub media_ready: bool,
}

pub struct E2eeMember {
    keyring: Keyring,
    in_voice: bool,
    join_timer: Option<(Instant, JoinTimer)>,
    failed_joins: u32,
    /// Waiting for CreateGroup or a Welcome after sending a key package.
    awaiting_keys: bool,
    /// The socket is down and the session waits to be resumed: no timer about joining runs.
    detached: bool,
    /// The epoch whose Welcome added us. Its Execute is when video may resume.
    joined_epoch: Option<u64>,
    media_ready: bool,
    fatal: Option<FatalReason>,
    kids: EngineKids,
    next_engine: u64,
    /// The hash of the sending key last handed out, or `None` when not sending.
    key_seen: Option<u64>,
    /// `in_voice && media_ready` as last reported.
    media_ready_seen: bool,
    out: Vec<Output>,
}

impl std::fmt::Debug for E2eeMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("E2eeMember")
            .field("client_id", &self.keyring.client_id())
            .field("in_voice", &self.in_voice)
            .field("epoch", &self.keyring.epoch())
            .field("awaiting_keys", &self.awaiting_keys)
            .field("detached", &self.detached)
            .field("failed_joins", &self.failed_joins)
            .field("media_ready", &self.media_ready)
            .field("fatal", &self.fatal)
            .finish_non_exhaustive()
    }
}

fn decode(text: &str) -> Result<Vec<u8>, MlsError> {
    STANDARD
        .decode(text.as_bytes())
        .map_err(|_| MlsError::Malformed)
}

fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// A random frame counter start in the lower half of the u32 range.
fn random_counter_start() -> u32 {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).expect("the OS random source failed");
    u32::from_ne_bytes(bytes) >> 1
}

impl E2eeMember {
    /// The member of the client `client_id`. Its credential and frame keys are bound to it. A
    /// different account needs a new member.
    pub fn new(client_id: u64) -> Self {
        Self {
            keyring: Keyring::new(client_id),
            in_voice: false,
            join_timer: None,
            failed_joins: 0,
            awaiting_keys: false,
            detached: false,
            joined_epoch: None,
            media_ready: false,
            fatal: None,
            kids: EngineKids::default(),
            next_engine: 1,
            key_seen: None,
            media_ready_seen: false,
            out: Vec::new(),
        }
    }

    pub fn client_id(&self) -> u64 {
        self.keyring.client_id()
    }

    // ─── Inputs ──────────────────────────────────────────────────

    /// Joins the channel's group, after a voice session's first Channel snapshot (`moved`
    /// false) or after a channel move (`moved` true). `params` is the snapshot's `GroupParams`;
    /// without them the node can't be spoken to and the call fails as UpdateRequired.
    ///
    /// A new session in the same channel keeps the group: its key package replaces our leaf in
    /// the same group, and the old keys bridge the gap. A move drops it.
    pub fn join(&mut self, params: Option<&GroupParams>, moved: bool, now: Now) -> Vec<Output> {
        match params {
            None => {
                tracing::error!("the channel snapshot has no group params");
                self.fail_call(FatalReason::UpdateRequired, "no group params");
            }
            Some(params) => self.join_voice(params, moved, now),
        }
        self.finish()
    }

    fn join_voice(&mut self, params: &GroupParams, moved: bool, now: Now) {
        self.in_voice = true;
        self.detached = false;
        self.fatal = None;
        self.failed_joins = 0;
        let set = decode(&params.external_sender).and_then(|sender| {
            self.keyring
                .set_params(params.ciphersuite, &sender, params.format)
        });
        if let Err(err) = set {
            tracing::error!(
                ciphersuite = params.ciphersuite,
                format = params.format,
                %err,
                "node group params refused"
            );
            self.fail_call(FatalReason::UpdateRequired, &format!("group params: {err}"));
            return;
        }
        if moved {
            self.keyring.leave(&mut self.out);
            self.media_ready = false;
        }
        self.joined_epoch = None;
        self.send_key_package(now);
    }

    /// Left voice: drops the group and every key.
    pub fn leave(&mut self) -> Vec<Output> {
        self.in_voice = false;
        self.awaiting_keys = false;
        self.detached = false;
        self.join_timer = None;
        self.joined_epoch = None;
        self.media_ready = false;
        self.fatal = None;
        self.failed_joins = 0;
        self.keyring.leave(&mut self.out);
        self.finish()
    }

    /// The voice session ended, and a new session will `join`. Nothing can be sent until then;
    /// the group and its keys stay, since that session's key package replaces our leaf in it.
    pub fn session_ended(&mut self) -> Vec<Output> {
        self.awaiting_keys = false;
        self.detached = false;
        self.join_timer = None;
        self.finish()
    }

    /// The voice socket is down and the session waits to be resumed. Nothing reaches the node
    /// until then, so nothing can answer a join either: the join timeout and a rate limited key
    /// package's retry stop, and a member waiting for keys keeps waiting.
    pub fn detach(&mut self) -> Vec<Output> {
        if self.in_voice {
            self.detached = true;
            self.join_timer = None;
        }
        self.finish()
    }

    /// The detached session was resumed. The node has no timer on a key package, and one sent
    /// around the drop may never have reached it, so a member without a group, or one waiting
    /// for keys, sends a fresh key package and starts its join timeout over. Any other member
    /// sends nothing.
    pub fn resume(&mut self, now: Now) -> Vec<Output> {
        self.detached = false;
        if self.in_voice
            && self.fatal.is_none()
            && (self.awaiting_keys || self.keyring.epoch().is_none())
        {
            self.send_key_package(now);
        }
        self.finish()
    }

    /// The node refused `request` (an Error naming the session before the Sync behind it). Only
    /// a key package's refusal counts: RateLimited sends it again after `RATE_LIMIT_RETRY`, any
    /// other refusal fails the join. A socket that went down is no refusal: the next session
    /// starts the join over.
    pub fn request_failed(
        &mut self,
        request: &GroupRequest,
        code: ErrorCode,
        message: &str,
        now: Now,
    ) -> Vec<Output> {
        if matches!(request, GroupRequest::KeyPackage { .. }) && self.awaiting_keys {
            if code == ErrorCode::RateLimited {
                tracing::debug!("key package rate limited, sending it again later");
                // Detached, the resume sends a fresh one instead.
                if !self.detached {
                    self.join_timer = Some((now.at + RATE_LIMIT_RETRY, JoinTimer::RateLimitRetry));
                }
            } else {
                self.fail_join(&format!("refused: {message}"), now);
            }
        }
        self.finish()
    }

    /// When `poll` should run next.
    pub fn deadline(&self) -> Option<Instant> {
        let retire = self.keyring.next_retire();
        let join = self.join_timer.map(|(at, _)| at);
        match (retire, join) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Runs every timer that is due, in the order they come due.
    pub fn poll(&mut self, now: Now) -> Vec<Output> {
        loop {
            let retire = self.keyring.next_retire().filter(|at| *at <= now.at);
            let join = self.join_timer.filter(|(at, _)| *at <= now.at);
            match (retire, join) {
                (Some(at), join) if join.is_none_or(|(join_at, _)| at <= join_at) => {
                    self.keyring.retire_next(&mut self.out);
                }
                (_, Some((_, timer))) => {
                    self.join_timer = None;
                    match timer {
                        JoinTimer::Timeout => {
                            if self.awaiting_keys {
                                self.fail_join("join timed out", now);
                            }
                        }
                        JoinTimer::RateLimitRetry => self.send_key_package(now),
                    }
                }
                _ => break,
            }
        }
        self.finish()
    }

    /// One `Group` event from the node. Ignored outside voice and after a fatal failure.
    pub fn handle_event(&mut self, event: &GroupEvent, now: Now) -> Vec<Output> {
        if self.in_voice && self.fatal.is_none() {
            self.handle_group_event(event, now);
        }
        self.finish()
    }

    fn handle_group_event(&mut self, event: &GroupEvent, now: Now) {
        match event {
            GroupEvent::CreateGroup { group_id } => {
                let founded = decode(group_id).and_then(|group_id| {
                    self.keyring.found(&group_id, now.unix_secs, &mut self.out)
                });
                let info = match founded {
                    Ok(info) => info,
                    Err(err) => {
                        tracing::error!(%err, "could not found the group");
                        return self.fail_join("found", now);
                    }
                };
                self.out.push(Output::SendKeyFrames);
                self.mark_keyed();
                self.joined_epoch = Some(0);
                // The founder is alone and already sending.
                self.media_ready = true;
                self.send(GroupRequest::GroupCreated {
                    group_info: encode(&info),
                });
            }

            GroupEvent::Proposals {
                epoch,
                proposals,
                committer,
            } => {
                let taken = proposals
                    .iter()
                    .map(|proposal| decode(proposal))
                    .collect::<Result<Vec<_>, _>>()
                    .and_then(|proposals| self.keyring.proposals(*epoch, &proposals));
                if let Err(err) = taken {
                    // While waiting for a welcome, our old leaf may still see the old group's
                    // traffic.
                    if self.awaiting_keys {
                        return;
                    }
                    tracing::warn!(epoch, %err, "rejected proposals");
                    return self.fail_join("proposals", now);
                }
                if committer.as_str() == self.client_id().to_string() {
                    self.commit_as(*epoch);
                }
            }

            GroupEvent::CommitRequested { epoch } => self.commit_as(*epoch),

            GroupEvent::Commit { epoch, commit } => {
                let applied = decode(commit)
                    .and_then(|commit| self.keyring.apply_commit(*epoch, &commit, &mut self.out));
                match applied {
                    Err(err) => {
                        if self.awaiting_keys {
                            return;
                        }
                        tracing::warn!(epoch, %err, "rejected a commit");
                        self.fail_join("commit", now);
                    }
                    // The commit removed us while we're still in the channel.
                    Ok(None) => {
                        if !self.awaiting_keys {
                            self.fail_join("removed", now);
                        }
                    }
                    Ok(Some(next)) => self.send(GroupRequest::Ready { epoch: next }),
                }
            }

            GroupEvent::Welcome {
                epoch,
                welcome,
                ratchet_tree,
            } => {
                let rejoin = self.keyring.epoch().is_some() && self.media_ready;
                let joined = decode(welcome).and_then(|welcome| {
                    let tree = decode(ratchet_tree)?;
                    self.keyring.join(*epoch, &welcome, &tree, &mut self.out)
                });
                if let Err(err) = joined {
                    tracing::warn!(epoch, %err, "rejected a welcome");
                    return self.fail_join("welcome", now);
                }
                self.mark_keyed();
                self.joined_epoch = Some(*epoch);
                // A rejoin into the group we were already sending in keeps video flowing. A
                // first join waits for this epoch's Execute, so the first keyframe is one it can
                // decrypt.
                self.media_ready = rejoin;
            }

            GroupEvent::Execute { epoch } => {
                // Fails when we never entered this epoch, e.g. its Welcome went to our replaced
                // leaf.
                let Ok(replaced) = self.keyring.execute(*epoch) else {
                    return;
                };
                self.out.push(Output::SendKeyFrames);
                if let Some(replaced) = replaced {
                    self.keyring.retire_at(now.at + RETIRE_AFTER, replaced);
                }
                if !self.media_ready && Some(*epoch) == self.joined_epoch {
                    self.media_ready = true;
                }
            }

            // The node asked (lost events, or a refound). Not a failure of ours.
            GroupEvent::Rejoin => self.send_key_package(now),
        }
    }

    // ─── Native encoders ─────────────────────────────────────────

    /// Registers a native encoder: the sending key, a kid of its own (never handed out twice
    /// under one key) and a random counter start. Later changes of the key come as
    /// `Output::SendingKey`; the engine keeps its kid through them.
    pub fn register_engine(&mut self) -> Result<EngineKey, EngineKeyError> {
        self.check_engine_key();
        let key = self
            .keyring
            .sending_key()
            .ok_or(EngineKeyError::NotSending)?;
        let engine = EngineId(self.next_engine);
        self.next_engine += 1;
        let kid = self
            .kids
            .take(engine, sending_key_hash(&key))
            .ok_or(EngineKeyError::NoKid)?;
        Ok(EngineKey {
            engine,
            kid,
            counter: random_counter_start(),
            key,
        })
    }

    /// The engine is gone. Its kid stays used under every key it was used under.
    pub fn release_engine(&mut self, engine: EngineId) {
        self.kids.release(engine);
    }

    /// The kid of a registered engine.
    pub fn engine_kid(&self, engine: EngineId) -> Option<u8> {
        self.kids.kid_of(engine)
    }

    // ─── State ───────────────────────────────────────────────────

    /// The key this client sends under now, if any.
    pub fn sending_key(&self) -> Option<SendingKey> {
        self.keyring.sending_key()
    }

    /// The epochs this member can still decrypt, oldest first.
    pub fn kept_epochs(&self) -> Vec<u64> {
        self.keyring.kept_epochs()
    }

    pub fn status(&self) -> Status {
        let kind = if self.fatal.is_some() {
            StatusKind::Failed
        } else if self.in_voice && self.keyring.epoch().is_some() && !self.awaiting_keys {
            if self.media_ready {
                StatusKind::Ready
            } else {
                StatusKind::Keyed
            }
        } else if self.in_voice {
            StatusKind::Joining
        } else {
            StatusKind::Idle
        };
        let keyed = matches!(kind, StatusKind::Ready | StatusKind::Keyed);
        Status {
            kind,
            fatal: self.fatal,
            epoch: self.keyring.epoch().filter(|_| keyed),
            call_code: if keyed {
                self.keyring.call_code()
            } else {
                None
            },
            roster: if keyed {
                self.keyring.roster()
            } else {
                Vec::new()
            },
            media_ready: self.in_voice && self.media_ready,
        }
    }

    // ─── Internals ───────────────────────────────────────────────

    fn send(&mut self, request: GroupRequest) {
        self.out.push(Output::Request(request));
    }

    /// Asks to join (or rejoin) with a fresh key package, and starts the join timeout.
    fn send_key_package(&mut self, now: Now) {
        if !self.in_voice || self.fatal.is_some() {
            return;
        }
        let key_package = match self.keyring.key_package(now.unix_secs) {
            Ok(key_package) => key_package,
            Err(err) => {
                tracing::error!(%err, "could not make a key package");
                return self.fail_join("key-package", now);
            }
        };
        self.awaiting_keys = true;
        // Detached, nothing can answer it until the resume, which starts the join over.
        self.join_timer = (!self.detached).then_some((now.at + JOIN_TIMEOUT, JoinTimer::Timeout));
        self.send(GroupRequest::KeyPackage {
            key_package: encode(&key_package),
        });
    }

    /// A join that failed on our side: a timeout, or a commit, welcome or proposal we couldn't
    /// process. After MAX_FAILED_JOINS in a row the call can't be encrypted, and E2EE is
    /// mandatory.
    fn fail_join(&mut self, reason: &str, now: Now) {
        self.failed_joins += 1;
        tracing::warn!(
            reason,
            attempt = self.failed_joins,
            of = MAX_FAILED_JOINS,
            "join failed"
        );
        if self.failed_joins >= MAX_FAILED_JOINS {
            self.join_timer = None;
            self.fail_call(FatalReason::E2eeFailed, reason);
            return;
        }
        self.send_key_package(now);
    }

    fn fail_call(&mut self, reason: FatalReason, detail: &str) {
        self.fatal = Some(reason);
        self.out.push(Output::Fatal(Fatal {
            reason,
            detail: detail.to_owned(),
        }));
    }

    fn mark_keyed(&mut self) {
        self.awaiting_keys = false;
        self.failed_joins = 0;
        self.join_timer = None;
    }

    fn commit_as(&mut self, epoch: u64) {
        match self.keyring.commit() {
            Ok((commit, welcome)) => self.send(GroupRequest::Commit {
                epoch,
                commit: encode(&commit),
                welcome: welcome.as_deref().map(encode),
            }),
            Err(err) => tracing::error!(epoch, %err, "could not commit"),
        }
    }

    /// Reports a change of the sending key, found by comparing after everything that can change
    /// it.
    fn check_engine_key(&mut self) {
        let current = self.keyring.sending_key();
        let seen = current.as_ref().map(sending_key_hash);
        if seen == self.key_seen {
            return;
        }
        self.key_seen = seen;
        self.kids.key_changed(seen);
        self.out.push(Output::SendingKey(current));
    }

    fn finish(&mut self) -> Vec<Output> {
        self.check_engine_key();
        let media_ready = self.in_voice && self.media_ready;
        if media_ready != self.media_ready_seen {
            self.media_ready_seen = media_ready;
            self.out.push(Output::MediaReady(media_ready));
        }
        std::mem::take(&mut self.out)
    }
}
