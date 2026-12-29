// The voice node's side of a channel's group, for tests: pylon-sfu's `channel/group/state.rs`
// (`GroupState`) ported line for line to a synchronous state machine, around the real delivery
// service (pylon-e2ee's `mls::ds`), and the session's `handle_e2ee_request` with its key package
// budget in front of it. Only the types differ: client ids are u64, bytes are base64 strings as
// they cross the wire, and effects come back as values.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pylon_e2ee::mls::{
    CIPHERSUITE, CheckedKeyPackage, MlsError, check_key_package,
    ds::{DsGroup, ExternalSenderKey},
};
use pylon_voice_signal::{ErrorCode, GroupEvent, GroupParams, GroupRequest, Snowflake};

fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Vec<u8> {
    STANDARD
        .decode(text)
        .expect("the node only gets base64 from members")
}

/// One session's membership of the channel: a new one for every voice session and every move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MemberRef {
    pub client_id: u64,
    pub generation: u64,
}

/// The node's E2EE settings, as `E2eeConfig::default()`.
#[derive(Clone, Debug)]
pub struct E2eeConfig {
    pub format: u8,
    pub batch_window: Duration,
    pub committer_timeout: Duration,
    pub ready_deadline: Duration,
    pub key_package_burst: u32,
    pub key_package_refill: Duration,
}

impl Default for E2eeConfig {
    fn default() -> Self {
        Self {
            format: pylon_e2ee::Format::V1 as u8,
            batch_window: Duration::from_millis(50),
            committer_timeout: Duration::from_secs(1),
            ready_deadline: Duration::from_secs(2),
            key_package_burst: 3,
            key_package_refill: Duration::from_secs(5),
        }
    }
}

/// A group event and the members it is for.
#[derive(Debug, Clone)]
pub struct Effect {
    pub to: HashSet<MemberRef>,
    pub event: GroupEvent,
}

// Shaped as the node's own, which carries the checked key package unboxed.
#[allow(clippy::large_enum_variant)]
pub enum GroupInput {
    KeyPackage(MemberRef, CheckedKeyPackage),
    GroupCreated(MemberRef, Vec<u8>),
    Commit {
        member: MemberRef,
        epoch: u64,
        commit: Vec<u8>,
        welcome: Option<Vec<u8>>,
    },
    Ready(MemberRef, u64),
    Left(MemberRef),
    Paused(MemberRef),
    Resumed(MemberRef),
}

struct Leaf {
    member: MemberRef,
    since: u64,
}

struct Joiner {
    key_package: CheckedKeyPackage,
    seq: u64,
}

enum Phase {
    Idle,
    Batching {
        until: Instant,
    },
    Founding {
        founder: MemberRef,
        group_id: Vec<u8>,
        deadline: Instant,
    },
    Proposed {
        epoch: u64,
        committer: MemberRef,
        tried: Vec<MemberRef>,
        removes: Vec<u32>,
        adds: Vec<(MemberRef, Joiner)>,
        deadline: Instant,
    },
    Transition {
        epoch: u64,
        waiting: HashSet<MemberRef>,
        deadline: Instant,
    },
}

pub struct GroupState {
    channel: u64,
    boot: u64,
    pub sender: ExternalSenderKey,
    config: E2eeConfig,
    incarnation: u64,
    seq: u64,
    group: Option<DsGroup>,
    roster: BTreeMap<u32, Leaf>,
    joining: HashMap<MemberRef, Joiner>,
    leaving: BTreeSet<u32>,
    gone: HashSet<MemberRef>,
    detached: HashSet<MemberRef>,
    phase: Phase,
    out: Vec<Effect>,
}

impl GroupState {
    pub fn new(channel: u64, boot: u64, config: E2eeConfig) -> Self {
        Self {
            channel,
            boot,
            sender: ExternalSenderKey::generate().unwrap(),
            config,
            incarnation: 0,
            seq: 0,
            group: None,
            roster: BTreeMap::new(),
            joining: HashMap::new(),
            leaving: BTreeSet::new(),
            gone: HashSet::new(),
            detached: HashSet::new(),
            phase: Phase::Idle,
            out: Vec::new(),
        }
    }

    /// The `GroupParams` in every snapshot.
    pub fn params(&self) -> GroupParams {
        GroupParams {
            ciphersuite: u16::from(CIPHERSUITE),
            external_sender: b64(self.sender.encoded()),
            format: self.config.format,
        }
    }

    pub fn config(&self) -> &E2eeConfig {
        &self.config
    }

    pub fn epoch(&self) -> Option<u64> {
        self.group.as_ref().map(DsGroup::epoch)
    }

    pub fn group_id(&self) -> Option<Vec<u8>> {
        self.group.as_ref().map(|group| group.group_id().to_vec())
    }

    /// The client ids with a leaf in the node's view of the group.
    pub fn leaves(&self) -> Vec<u64> {
        self.group.as_ref().map_or_else(Vec::new, |group| {
            group.leaves().into_iter().map(|(_, id)| id).collect()
        })
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    pub fn deadline(&self) -> Option<Instant> {
        match &self.phase {
            Phase::Idle => None,
            Phase::Batching { until } => Some(*until),
            Phase::Founding { deadline, .. }
            | Phase::Proposed { deadline, .. }
            | Phase::Transition { deadline, .. } => Some(*deadline),
        }
    }

    pub fn handle(&mut self, input: GroupInput, now: Instant) -> Vec<Effect> {
        match input {
            GroupInput::KeyPackage(member, key_package) => {
                self.key_package(member, key_package, now)
            }
            GroupInput::GroupCreated(member, info) => self.group_created(member, &info, now),
            GroupInput::Commit {
                member,
                epoch,
                commit,
                welcome,
            } => self.commit(member, epoch, commit, welcome, now),
            GroupInput::Ready(member, epoch) => self.ready(member, epoch, now),
            GroupInput::Left(member) => self.left(member, now),
            GroupInput::Paused(member) => self.detach(member, now),
            GroupInput::Resumed(member) => {
                self.detached.remove(&member);
            }
        }
        std::mem::take(&mut self.out)
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            match &self.phase {
                Phase::Idle => {}
                Phase::Batching { .. } => {
                    self.phase = Phase::Idle;
                    self.batch(now);
                }
                Phase::Founding { founder, .. } => {
                    let founder = *founder;
                    self.found(Some(founder), now);
                }
                Phase::Proposed { .. } => self.failover(now),
                Phase::Transition { .. } => self.execute(now),
            }
        }
        std::mem::take(&mut self.out)
    }

    fn emit(&mut self, to: impl IntoIterator<Item = MemberRef>, event: GroupEvent) {
        let to: HashSet<MemberRef> = to.into_iter().collect();
        if !to.is_empty() {
            self.out.push(Effect { to, event });
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn leaf_of(&self, member: MemberRef) -> Option<u32> {
        self.roster
            .iter()
            .find(|(_, leaf)| leaf.member == member)
            .map(|(index, _)| *index)
    }

    fn key_package(&mut self, member: MemberRef, key_package: CheckedKeyPackage, now: Instant) {
        let newer = |other: &MemberRef| {
            other.client_id == member.client_id && other.generation > member.generation
        };
        let in_flight = match &self.phase {
            Phase::Proposed { adds, .. } => adds.iter().any(|(other, _)| newer(other)),
            _ => false,
        };
        if in_flight
            || self.roster.values().any(|leaf| newer(&leaf.member))
            || self.joining.keys().any(newer)
        {
            return;
        }
        self.joining
            .retain(|other, _| other.client_id != member.client_id);
        let seq = self.next_seq();
        self.joining.insert(member, Joiner { key_package, seq });
        self.schedule(now);
    }

    fn detach(&mut self, member: MemberRef, now: Instant) {
        self.detached.insert(member);
        match &mut self.phase {
            Phase::Founding { founder, .. } if *founder == member => self.found(Some(member), now),
            Phase::Proposed { committer, .. } if *committer == member => self.failover(now),
            Phase::Transition { waiting, .. } => {
                waiting.remove(&member);
                if waiting.is_empty() {
                    self.execute(now);
                }
            }
            _ => {}
        }
    }

    fn left(&mut self, member: MemberRef, now: Instant) {
        self.detached.remove(&member);
        self.joining.remove(&member);
        if let Some(leaf) = self.leaf_of(member) {
            self.leaving.insert(leaf);
        }
        match &mut self.phase {
            Phase::Founding { founder, .. } if *founder == member => self.found(None, now),
            Phase::Proposed {
                committer, adds, ..
            } => {
                let committer = *committer == member;
                if adds.iter().any(|(other, _)| *other == member) {
                    self.gone.insert(member);
                }
                if committer {
                    self.failover(now);
                }
            }
            Phase::Transition { waiting, .. } => {
                waiting.remove(&member);
                if waiting.is_empty() {
                    self.execute(now);
                }
            }
            _ => {}
        }
        self.schedule(now);
    }

    fn schedule(&mut self, now: Instant) {
        if !matches!(self.phase, Phase::Idle) {
            return;
        }
        if self.group.is_none() {
            self.found(None, now);
            return;
        }
        let replacing = |leaf: &Leaf| {
            self.joining
                .keys()
                .any(|joiner| joiner.client_id == leaf.member.client_id)
        };
        let work = !self.joining.is_empty()
            || self
                .roster
                .iter()
                .any(|(index, leaf)| self.leaving.contains(index) || replacing(leaf));
        if work {
            self.phase = Phase::Batching {
                until: now + self.config.batch_window,
            };
        }
    }

    fn drop_group(&mut self) {
        self.group = None;
        self.roster.clear();
        self.leaving.clear();
        self.gone.clear();
    }

    fn found(&mut self, failed: Option<MemberRef>, now: Instant) {
        self.drop_group();
        let pick = self
            .joining
            .iter()
            .filter(|(member, _)| Some(**member) != failed)
            .min_by_key(|(member, joiner)| (self.detached.contains(member), joiner.seq))
            .or_else(|| self.joining.iter().min_by_key(|(_, joiner)| joiner.seq))
            .map(|(member, _)| *member);
        let Some(founder) = pick else {
            self.phase = Phase::Idle;
            return;
        };
        self.incarnation += 1;
        let group_id = [
            self.channel.to_be_bytes(),
            self.boot.to_be_bytes(),
            self.incarnation.to_be_bytes(),
        ]
        .concat();
        self.emit(
            [founder],
            GroupEvent::CreateGroup {
                group_id: b64(&group_id),
            },
        );
        self.phase = Phase::Founding {
            founder,
            group_id,
            deadline: now + self.config.committer_timeout,
        };
    }

    fn group_created(&mut self, member: MemberRef, info: &[u8], now: Instant) {
        let Phase::Founding {
            founder, group_id, ..
        } = &self.phase
        else {
            return;
        };
        if *founder != member {
            return;
        }
        match DsGroup::found(info, group_id, member.client_id, &self.sender) {
            Ok(group) => {
                let (index, _) = group.leaves()[0];
                self.joining.remove(&member);
                let since = self.next_seq();
                self.roster.insert(index, Leaf { member, since });
                self.group = Some(group);
                self.phase = Phase::Idle;
                self.schedule(now);
            }
            Err(MlsError::WrongGroup) => {}
            Err(_) => self.found(Some(member), now),
        }
    }

    fn batch(&mut self, now: Instant) {
        let replacing: HashSet<u64> = self.joining.keys().map(|member| member.client_id).collect();
        let removes: Vec<u32> = self
            .roster
            .iter()
            .filter(|(index, leaf)| {
                self.leaving.contains(index) || replacing.contains(&leaf.member.client_id)
            })
            .map(|(index, _)| *index)
            .collect();
        let survivors = self.survivors(&removes, &[]);
        let Some(committer) = self.pick(&survivors) else {
            self.found(None, now);
            return;
        };
        let mut adds: Vec<(MemberRef, Joiner)> = self.joining.drain().collect();
        adds.sort_by_key(|(_, joiner)| joiner.seq);
        let key_packages = adds
            .iter()
            .map(|(_, joiner)| joiner.key_package.clone())
            .collect();
        let group = self.group.as_mut().expect("batching without a group");
        let epoch = group.epoch();
        let proposals = match group.propose(&self.sender, &removes, key_packages) {
            Ok(proposals) => proposals,
            Err(_) => {
                self.joining.extend(adds);
                let everyone: Vec<MemberRef> =
                    self.roster.values().map(|leaf| leaf.member).collect();
                self.emit(everyone, GroupEvent::Rejoin);
                self.found(None, now);
                return;
            }
        };
        self.emit(
            survivors,
            GroupEvent::Proposals {
                epoch,
                proposals: proposals.iter().map(|p| b64(p)).collect(),
                committer: Snowflake::from(committer.client_id),
            },
        );
        self.phase = Phase::Proposed {
            epoch,
            committer,
            tried: vec![committer],
            removes,
            adds,
            deadline: now + self.config.committer_timeout,
        };
    }

    fn survivors(&self, removes: &[u32], skip: &[MemberRef]) -> Vec<MemberRef> {
        self.roster
            .iter()
            .filter(|(index, leaf)| {
                !removes.contains(index)
                    && !self.leaving.contains(index)
                    && !skip.contains(&leaf.member)
            })
            .map(|(_, leaf)| leaf.member)
            .collect()
    }

    fn pick(&self, members: &[MemberRef]) -> Option<MemberRef> {
        self.roster
            .values()
            .filter(|leaf| members.contains(&leaf.member))
            .min_by_key(|leaf| (self.detached.contains(&leaf.member), leaf.since))
            .map(|leaf| leaf.member)
    }

    fn failover(&mut self, now: Instant) {
        let Phase::Proposed { removes, tried, .. } = &self.phase else {
            return;
        };
        let next = self.pick(&self.survivors(removes, tried));
        let Some(next) = next else {
            self.rejoin_and_refound(now);
            return;
        };
        let Phase::Proposed {
            epoch,
            committer,
            tried,
            deadline,
            ..
        } = &mut self.phase
        else {
            return;
        };
        *committer = next;
        tried.push(next);
        *deadline = now + self.config.committer_timeout;
        let epoch = *epoch;
        self.emit([next], GroupEvent::CommitRequested { epoch });
    }

    fn rejoin_and_refound(&mut self, now: Instant) {
        let Phase::Proposed { removes, adds, .. } = std::mem::replace(&mut self.phase, Phase::Idle)
        else {
            return;
        };
        let survivors = self.survivors(&removes, &[]);
        self.emit(survivors, GroupEvent::Rejoin);
        for (member, joiner) in adds {
            if !self.gone.contains(&member) {
                self.joining.insert(member, joiner);
            }
        }
        self.found(None, now);
    }

    fn commit(
        &mut self,
        member: MemberRef,
        epoch: u64,
        commit: Vec<u8>,
        welcome: Option<Vec<u8>>,
        now: Instant,
    ) {
        let Phase::Proposed {
            epoch: proposed,
            removes,
            ..
        } = &self.phase
        else {
            return;
        };
        if *proposed != epoch
            || self
                .leaf_of(member)
                .is_none_or(|index| removes.contains(&index))
        {
            return;
        }
        let group = self.group.as_mut().expect("proposed without a group");
        let Ok(merged) = group.commit(member.client_id, &commit, welcome.as_deref()) else {
            return;
        };
        let Phase::Proposed { removes, adds, .. } = std::mem::replace(&mut self.phase, Phase::Idle)
        else {
            unreachable!();
        };
        let old_roster: Vec<MemberRef> = self
            .roster
            .iter()
            .filter(|(index, _)| !removes.contains(index))
            .map(|(_, leaf)| leaf.member)
            .collect();
        let waiting: HashSet<MemberRef> = self
            .survivors(&removes, &[])
            .into_iter()
            .filter(|member| !self.detached.contains(member))
            .collect();
        for index in &removes {
            self.roster.remove(index);
            self.leaving.remove(index);
        }
        let leaves = self.group.as_ref().expect("merged a group").leaves();
        let mut joiners = Vec::with_capacity(adds.len());
        for (member, _) in adds {
            let leaf = leaves.iter().find(|(index, client)| {
                *client == member.client_id && !self.roster.contains_key(index)
            });
            let Some(&(index, _)) = leaf else {
                continue;
            };
            let since = self.next_seq();
            self.roster.insert(index, Leaf { member, since });
            if self.gone.remove(&member) {
                self.leaving.insert(index);
            }
            joiners.push(member);
        }
        self.emit(
            old_roster.iter().copied(),
            GroupEvent::Commit {
                epoch,
                commit: b64(&commit),
            },
        );
        if let Some(welcome) = merged.welcome {
            match self.group.as_ref().expect("merged a group").ratchet_tree() {
                Ok(tree) => self.emit(
                    joiners,
                    GroupEvent::Welcome {
                        epoch: merged.epoch,
                        welcome: b64(&welcome),
                        ratchet_tree: b64(&tree),
                    },
                ),
                Err(_) => self.emit(joiners, GroupEvent::Rejoin),
            }
        }
        let nobody_waiting = waiting.is_empty();
        self.phase = Phase::Transition {
            epoch: merged.epoch,
            waiting,
            deadline: now + self.config.ready_deadline,
        };
        if nobody_waiting {
            self.execute(now);
        }
    }

    fn ready(&mut self, member: MemberRef, epoch: u64, now: Instant) {
        let Phase::Transition {
            epoch: transition,
            waiting,
            ..
        } = &mut self.phase
        else {
            return;
        };
        if *transition != epoch {
            return;
        }
        waiting.remove(&member);
        if waiting.is_empty() {
            self.execute(now);
        }
    }

    fn execute(&mut self, now: Instant) {
        let Phase::Transition { epoch, .. } = std::mem::replace(&mut self.phase, Phase::Idle)
        else {
            return;
        };
        let everyone: Vec<MemberRef> = self.roster.values().map(|leaf| leaf.member).collect();
        self.emit(everyone, GroupEvent::Execute { epoch });
        self.schedule(now);
    }
}

/// The session's token bucket on key packages (pylon-sfu session.rs `KeyPackageBudget`).
pub struct KeyPackageBudget {
    tokens: u32,
    burst: u32,
    refill: Duration,
    last: Instant,
}

impl KeyPackageBudget {
    pub fn new(config: &E2eeConfig, now: Instant) -> Self {
        Self {
            tokens: config.key_package_burst,
            burst: config.key_package_burst,
            refill: config.key_package_refill,
            last: now,
        }
    }

    pub fn take(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_nanos();
        let earned = u32::try_from(elapsed / self.refill.as_nanos().max(1)).unwrap_or(u32::MAX);
        self.tokens = self.tokens.saturating_add(earned).min(self.burst);
        if self.tokens == self.burst {
            self.last = now;
        } else {
            self.last += self.refill * earned;
        }
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }
}

/// The session's `handle_e2ee_request`: checks a key package in place (budget, then the MLS
/// checks against the session's client id) and turns every request into the group's input. An
/// `Err` is the Error the session answers with.
pub fn session_request(
    member: MemberRef,
    budget: &mut KeyPackageBudget,
    request: &GroupRequest,
    now: Instant,
) -> Result<GroupInput, (ErrorCode, String)> {
    Ok(match request {
        GroupRequest::KeyPackage { key_package } => {
            if !budget.take(now) {
                return Err((ErrorCode::RateLimited, "too many key packages".into()));
            }
            let checked = check_key_package(&unb64(key_package), member.client_id)
                .map_err(|err| (ErrorCode::InvalidArgument, format!("key package: {err}")))?;
            GroupInput::KeyPackage(member, checked)
        }
        GroupRequest::GroupCreated { group_info } => {
            GroupInput::GroupCreated(member, unb64(group_info))
        }
        GroupRequest::Commit {
            epoch,
            commit,
            welcome,
        } => GroupInput::Commit {
            member,
            epoch: *epoch,
            commit: unb64(commit),
            welcome: welcome.as_deref().map(unb64),
        },
        GroupRequest::Ready { epoch } => GroupInput::Ready(member, *epoch),
    })
}
