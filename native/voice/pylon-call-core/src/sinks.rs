// Which of the channel's sources this client receives, and where each of its sinks stands. No I/O:
// every change returns the steps to take on the voice socket and in the receiving session, which
// the caller takes.
//
// Other members' microphones get a sink, as soon as the receive transport is connected, as the
// Electron client receives every microphone the moment it exists; with `--watch` (diagnostics),
// so do their webcams or streams, through the same steps, and with streams watched their sound
// too, so that a watched share's picture can be held to the sound played with it. A sink goes
// through the Electron client's steps for audio (soup/index.js, `createSinkFor`): CreateSink; then
// the sink joins the receiving session before the node is asked to start it flowing
// (ConfigureSink with `paused: false`, since the node makes every sink paused), so its first
// packet is not dropped as unknown.
//
// A sink that fails (its CreateSink or ConfigureSink refused, or the receiving session not taking
// it) is made again after a short wait, as the Electron client retries a microphone's sink
// (`ensureAudioSink`): 250 ms, 750 ms, then 2 s (`life::SINK_RETRY_DELAYS`). After that its source
// goes without a sink until a new snapshot lists it again; the call goes on. A sink refused
// because its source is gone is not retried: the SourcesRemoved is on its way.
//
// A stream's sources (its picture and its sound) get a sink only once the backend has granted us
// a watch of the stream, as in the Electron client (soup/index.js, `ensureStreamWatch` and
// `requestSink`): the grant is asked on the event socket (op 9) as soon as one of the stream's
// sources is seen, once per stream, and the stream's sinks are asked of the node when it is
// answered (op 13). A refusal is not asked again until a new snapshot lists the channel. A sink
// the node denies for want of the grant asks for it again, once until a new snapshot. A grant that
// comes when nothing of its stream is wanted any more is given back (op 10); one whose stream's
// sources all went goes with them, and leaving takes every grant back, so neither says anything.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use pylon_call_api::{TileKey, VideoSource};
use pylon_media::SinkId;
use pylon_voice_signal::{
    LocalId, NodeId, Snowflake, Source, SourceType, StreamKey, Ticket, life::sink_retry_delay,
};

/// Periodic retry interval for a failed remote microphone sink after the initial fast retries.
pub const MIC_SLOW_RETRY_DELAY: Duration = Duration::from_secs(30);

/// Tile identifier for a video (or stream-audio) source; `None` for microphones.
pub fn source_tile_key(source: &Source) -> Option<TileKey> {
    let kind = match source.kind {
        SourceType::Stream | SourceType::StreamAudio => VideoSource::Screen,
        SourceType::Webcam => VideoSource::Camera,
        SourceType::Microphone => return None,
    };
    Some(TileKey {
        client: source.owner.clone(),
        source: kind,
    })
}

/// What becomes of a source whose sink failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Its sink is made again after `delay`: retry number `attempt`, from 1.
    After { attempt: u32, delay: Duration },
    /// Its budget is spent after `attempts` retries: no sink until a new snapshot.
    GaveUp { attempts: u32 },
    /// Not retried: its source is gone, or no longer wanted.
    No,
}

/// One thing to do for the sinks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Send CreateSink for this source, and report its ticket with `creating`.
    Create(NodeId),
    /// Close this sink on the node: we let go of it, and the node still has it.
    Close(LocalId),
    /// Take this sink out of the receiving session.
    Remove(SinkId),
    /// Ask the backend for the grant to watch this stream (event socket op 9), and report its
    /// answer with `granted` or `refused`.
    Watch(StreamKey),
    /// Give this stream's grant back (event socket op 10): nothing of it is wanted any more.
    StopWatching(StreamKey),
}

/// Where the backend's grant to watch a stream stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grant {
    /// Op 9 sent, not answered yet.
    Asked,
    /// Op 13 came: the node takes sinks on the stream's sources.
    Granted,
    /// The backend refused it: not asked again until a new snapshot.
    Refused(String),
}

/// Whether `source` is a stream's, its picture or its sound: its sink needs the stream's grant.
fn of_a_stream(source: &Source) -> bool {
    matches!(source.kind, SourceType::Stream | SourceType::StreamAudio)
}

/// Where a CreateSink's answer leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landed {
    /// The source is still wanted: add the sink to the receiving session, send its ConfigureSink
    /// and report both with `resuming`.
    Start { source: NodeId, owner: Snowflake },
    /// The source went while the sink was being made: close the sink on the node.
    Discard(LocalId),
    /// Not a create of ours.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sink {
    /// CreateSink sent.
    Creating(Ticket),
    /// In the receiving session, and ConfigureSink `paused: false` sent.
    Resuming {
        node: LocalId,
        sink: SinkId,
        ticket: Ticket,
    },
    Flowing {
        node: LocalId,
        sink: SinkId,
    },
}

impl Sink {
    /// The sink's node and its place in the receiving session, once it has them.
    fn made(self) -> Option<(LocalId, SinkId)> {
        match self {
            Sink::Creating(_) => None,
            Sink::Resuming { node, sink, .. } | Sink::Flowing { node, sink } => Some((node, sink)),
        }
    }
}

#[derive(Debug, Default)]
pub struct Sinks {
    /// Every other member's source currently present in the channel, whether watched yet or not.
    known: BTreeMap<NodeId, Source>,
    /// The sources received: other members' microphones, and their sources of the kinds in
    /// `watch` or explicitly watched via `explicit_streams`.
    wanted: BTreeMap<NodeId, Source>,
    /// Kinds of other members' video sources received automatically (e.g. CLI `--watch`).
    watch: Vec<SourceType>,
    /// Streams explicitly requested via `watch_stream` (survives reconnect and codec swap).
    explicit_streams: BTreeSet<StreamKey>,
    /// Tiles (screen shares and cameras) explicitly watched via `watch_tile` (retained until
    /// their source appears and across session rebuilds).
    explicit_tiles: BTreeSet<TileKey>,
    /// Our sink of each source that has one, in whatever state.
    sinks: BTreeMap<NodeId, Sink>,
    /// The receive transport is connected, so sinks can be made.
    open: bool,
    /// Sources whose sink failed: retries made so far, and when the next is due (`None` once it
    /// is under way).
    retries: BTreeMap<NodeId, (u32, Option<Instant>)>,
    /// Sources whose retries are spent.
    given_up: BTreeSet<NodeId>,
    /// The grant of each stream a wanted source belongs to.
    grants: BTreeMap<StreamKey, Grant>,
    /// Streams whose grant was asked again after the node denied a sink on one of their sources,
    /// until a new snapshot.
    asked_again: BTreeSet<StreamKey>,
    /// Leaving: nothing is asked for, made or given back any more.
    left: bool,
}

impl Sinks {
    /// Receives other members' video sources of the kinds in `watch` too.
    pub fn watching(watch: Vec<SourceType>) -> Self {
        Self {
            watch,
            ..Self::default()
        }
    }

    /// Restores explicit stream watch intent across a session rebuild.
    pub fn with_watched_streams(mut self, streams: BTreeSet<StreamKey>) -> Self {
        self.explicit_streams = streams;
        self
    }

    /// Restores explicit tile watch intent (shares and cameras) across a session rebuild.
    pub fn with_watched_tiles(mut self, tiles: BTreeSet<TileKey>) -> Self {
        self.explicit_tiles = tiles;
        self
    }

    /// Current explicit stream watch intent (preserved across reconnects and codec swaps).
    pub fn watched_streams(&self) -> BTreeSet<StreamKey> {
        self.explicit_streams.clone()
    }

    /// Current explicit tile watch intent (preserved across reconnects and codec swaps).
    pub fn watched_tiles(&self) -> BTreeSet<TileKey> {
        self.explicit_tiles.clone()
    }

    /// Every other member's video source (`Stream` or `Webcam`) currently known in the channel.
    pub fn known_videos(&self) -> impl Iterator<Item = (&NodeId, &Source)> {
        self.known
            .iter()
            .filter(|(_, src)| matches!(src.kind, SourceType::Stream | SourceType::Webcam))
    }

    /// Current backend watch grant state for `key`, if any.
    pub fn grant_state(&self, key: &StreamKey) -> Option<&Grant> {
        self.grants.get(key)
    }

    /// Active receiving `SinkId` for `node`, if a sink has landed in the receiving session.
    pub fn sink_id(&self, node: &NodeId) -> Option<SinkId> {
        self.sinks
            .get(node)
            .and_then(|s| s.made())
            .map(|(_, id)| id)
    }

    /// Updates a known source's metadata (for example `paused` from `SourceUpdated`).
    pub fn source_updated(&mut self, source: &Source) {
        if let Some(existing) = self.known.get_mut(&source.node) {
            *existing = source.clone();
        }
        if let Some(existing) = self.wanted.get_mut(&source.node) {
            *existing = source.clone();
        }
    }

    /// Whether this client receives `source`: another member's microphone, a video source of a
    /// kind it watches automatically, or a source matching explicit stream/tile watch intent.
    pub fn wants(&self, source: &Source, me: &Snowflake) -> bool {
        &source.owner != me
            && match source.kind {
                SourceType::Microphone => true,
                SourceType::Stream | SourceType::StreamAudio => {
                    self.watch.contains(&SourceType::Stream)
                        || source
                            .stream_key
                            .as_ref()
                            .is_some_and(|key| self.explicit_streams.contains(key))
                        || self.explicit_tiles.contains(&TileKey {
                            client: source.owner.clone(),
                            source: VideoSource::Screen,
                        })
                }
                SourceType::Webcam => {
                    self.watch.contains(&SourceType::Webcam)
                        || self.explicit_tiles.contains(&TileKey {
                            client: source.owner.clone(),
                            source: VideoSource::Camera,
                        })
                }
            }
    }

    /// Starts or stops explicitly watching a remote tile (screen share or camera).
    ///
    /// Intent is retained even before the source appears and survives session rebuilds and codec
    /// replacements until turned off or the channel switches.
    pub fn watch_tile(&mut self, tile: TileKey, on: bool, me: &Snowflake) -> Vec<Step> {
        if on {
            if self.left {
                return Vec::new();
            }
            self.explicit_tiles.insert(tile.clone());
            let mut refused_keys: Vec<StreamKey> = Vec::new();
            for (node, source) in &self.known {
                if source_tile_key(source).as_ref() == Some(&tile) && self.wants(source, me) {
                    if let Some(key) = &source.stream_key
                        && matches!(self.grants.get(key), Some(Grant::Refused(_)))
                    {
                        refused_keys.push(key.clone());
                    }
                    self.wanted.insert(node.clone(), source.clone());
                }
            }
            for key in refused_keys {
                self.grants.remove(&key);
            }
            return self.ensure();
        }
        self.explicit_tiles.remove(&tile);
        let mut released_streams: BTreeSet<StreamKey> = BTreeSet::new();
        if tile.source == VideoSource::Screen {
            for source in self.known.values().chain(self.wanted.values()) {
                if source_tile_key(source).as_ref() == Some(&tile)
                    && let Some(key) = &source.stream_key
                {
                    self.explicit_streams.remove(key);
                    released_streams.insert(key.clone());
                }
            }
        }
        let matching: Vec<NodeId> = self
            .wanted
            .iter()
            .filter(|(_, src)| source_tile_key(src).as_ref() == Some(&tile) && !self.wants(src, me))
            .map(|(node, _)| node.clone())
            .collect();
        let mut steps = Vec::new();
        for node in matching {
            self.wanted.remove(&node);
            self.retries.remove(&node);
            self.given_up.remove(&node);
            if let Some((local, sink_id)) = self
                .sinks
                .get(&node)
                .and_then(|s| s.made())
                .and_then(|_| self.sinks.remove(&node).and_then(Sink::made))
            {
                steps.push(Step::Remove(sink_id));
                steps.push(Step::Close(local));
            }
        }
        for key in released_streams {
            if !self.wants_stream(&key) {
                let had_active_grant = matches!(
                    self.grants.remove(&key),
                    Some(Grant::Asked | Grant::Granted)
                );
                self.asked_again.remove(&key);
                if had_active_grant && !self.left {
                    steps.push(Step::StopWatching(key));
                }
            }
        }
        steps
    }

    /// A wanted source, as the channel lists it.
    pub fn source(&self, node: &NodeId) -> Option<&Source> {
        self.wanted.get(node)
    }

    /// Explicitly starts watching a remote screen share by stream key (`op 9`).
    ///
    /// Intent is remembered even before the stream's sources arrive and survives reconnects and
    /// codec swaps (`SourceReplaced`) until `stop_watching_stream` or a channel switch.
    pub fn watch_stream(&mut self, key: StreamKey, me: &Snowflake) -> Vec<Step> {
        if self.left {
            return Vec::new();
        }
        self.explicit_streams.insert(key.clone());
        for (node, source) in &self.known {
            if of_a_stream(source)
                && source.stream_key.as_ref() == Some(&key)
                && self.wants(source, me)
            {
                self.wanted.insert(node.clone(), source.clone());
            }
        }
        let mut steps = Vec::new();
        if matches!(self.grants.get(&key), Some(Grant::Refused(_))) {
            self.grants.remove(&key);
        }
        if !self.grants.contains_key(&key) {
            self.grants.insert(key.clone(), Grant::Asked);
            steps.push(Step::Watch(key));
        }
        steps.extend(self.ensure());
        steps
    }

    /// Stops explicitly watching a remote screen share: removes and closes its sinks and sends
    /// `op 10` (`Step::StopWatching`).
    pub fn stop_watching_stream(&mut self, key: &StreamKey) -> Vec<Step> {
        self.explicit_streams.remove(key);
        let mut steps = Vec::new();
        if !self.watch.contains(&SourceType::Stream) {
            let matching: Vec<NodeId> = self
                .wanted
                .iter()
                .filter(|(_, src)| of_a_stream(src) && src.stream_key.as_ref() == Some(key))
                .map(|(node, _)| node.clone())
                .collect();
            for node in matching {
                self.wanted.remove(&node);
                self.retries.remove(&node);
                self.given_up.remove(&node);
                if let Some((_, sink)) = self.sinks.get(&node).and_then(|s| s.made()) {
                    let (local, sink_id) = self
                        .sinks
                        .remove(&node)
                        .and_then(Sink::made)
                        .unwrap_or((LocalId(0), sink));
                    steps.push(Step::Remove(sink_id));
                    steps.push(Step::Close(local));
                }
            }
            let had_active_grant =
                matches!(self.grants.remove(key), Some(Grant::Asked | Grant::Granted));
            self.asked_again.remove(key);
            if had_active_grant && !self.left {
                steps.push(Step::StopWatching(key.clone()));
            }
        }
        steps
    }

    /// A source came into the channel.
    pub fn add(&mut self, source: &Source, me: &Snowflake) -> Vec<Step> {
        if &source.owner != me {
            self.known.insert(source.node.clone(), source.clone());
        }
        if !self.wants(source, me) {
            return Vec::new();
        }
        self.wanted.insert(source.node.clone(), source.clone());
        self.ensure()
    }

    /// Swaps a replaced source (`SourceReplaced`, e.g. codec switch) while preserving an active
    /// stream watch grant so the new source creates its sink without re-requesting `op 9`.
    pub fn replace(&mut self, old: &NodeId, new: &Source, me: &Snowflake) -> Vec<Step> {
        if &new.owner != me {
            self.known.insert(new.node.clone(), new.clone());
        }
        if self.wants(new, me) {
            self.wanted.insert(new.node.clone(), new.clone());
        }
        let mut steps = self.remove(old);
        steps.extend(self.ensure());
        steps
    }

    /// A source left the channel. The node closes our sink of it on its own, so only the
    /// receiving session lets go of it. A sink still being made is discarded when it lands.
    pub fn remove(&mut self, node: &NodeId) -> Vec<Step> {
        self.known.remove(node);
        self.wanted.remove(node);
        self.retries.remove(node);
        self.given_up.remove(node);
        self.forget_gone_streams();
        match self.sinks.get(node).copied() {
            Some(sink) => match sink.made() {
                Some((_, sink)) => {
                    self.sinks.remove(node);
                    vec![Step::Remove(sink)]
                }
                None => Vec::new(),
            },
            None => Vec::new(),
        }
    }

    /// A member left the channel: its sources and our sinks of them go. The node closes those
    /// sinks itself, as it does for a removed source, so only the receiving session lets go of
    /// them; the Electron client too drops a sink only on SourcesRemoved or the node's Closed.
    pub fn member_left(&mut self, owner: &Snowflake) -> Vec<Step> {
        self.known.retain(|_, src| &src.owner != owner);
        let theirs: Vec<NodeId> = self
            .wanted
            .iter()
            .filter(|(_, of)| &of.owner == owner)
            .map(|(node, _)| node.clone())
            .collect();
        let mut steps = Vec::new();
        for node in theirs {
            self.wanted.remove(&node);
            self.retries.remove(&node);
            self.given_up.remove(&node);
            if let Some((_, sink)) = self.sinks.get(&node).and_then(|sink| sink.made()) {
                self.sinks.remove(&node);
                steps.push(Step::Remove(sink));
            }
        }
        self.forget_gone_streams();
        steps
    }

    /// Drops all channel sources, active sinks, and stream watch grants when switching channels
    /// while keeping the receive transport open for the destination channel.
    pub fn clear_channel(&mut self) -> Vec<Step> {
        self.known.clear();
        self.wanted.clear();
        self.retries.clear();
        self.given_up.clear();
        self.explicit_streams.clear();
        self.explicit_tiles.clear();
        self.asked_again.clear();
        self.grants.clear();
        let mut steps = Vec::new();
        for sink in std::mem::take(&mut self.sinks).into_values() {
            if let Some((_, sink_id)) = sink.made() {
                steps.push(Step::Remove(sink_id));
            }
        }
        steps
    }

    /// The receive transport is connected: every wanted source gets its sink.
    pub fn open(&mut self) -> Vec<Step> {
        self.open = true;
        self.ensure()
    }

    /// A Watch for every wanted stream whose grant is not asked yet, at once; a Create for every
    /// wanted source without a sink, once the transport is connected and, for a stream's source,
    /// its grant is in. A snapshot repeats the sources: one whose sink was lost gets a new one
    /// here.
    pub fn ensure(&mut self) -> Vec<Step> {
        if self.left {
            return Vec::new();
        }
        let mut steps = Vec::new();
        let streams: Vec<StreamKey> = self
            .wanted
            .values()
            .filter(|source| of_a_stream(source))
            .filter_map(|source| source.stream_key.clone())
            .collect();
        for key in streams {
            if !self.grants.contains_key(&key) {
                self.grants.insert(key.clone(), Grant::Asked);
                steps.push(Step::Watch(key));
            }
        }
        if !self.open {
            return steps;
        }
        steps.extend(
            self.wanted
                .iter()
                .filter(|(node, _)| !self.sinks.contains_key(*node))
                .filter(|(node, _)| !self.given_up.contains(*node))
                .filter(|(node, _)| !matches!(self.retries.get(*node), Some((_, Some(_)))))
                .filter(|(_, source)| self.granted_for(source))
                .map(|(node, _)| Step::Create(node.clone())),
        );
        steps
    }

    /// Whether the node takes a sink on `source`: any source not a stream's, and a stream's once
    /// its grant is in. A stream's source without its key has no grant to ask for.
    fn granted_for(&self, source: &Source) -> bool {
        !of_a_stream(source)
            || source
                .stream_key
                .as_ref()
                .is_some_and(|key| self.grants.get(key) == Some(&Grant::Granted))
    }

    /// Whether a wanted source or explicit watch intent belongs to the stream `key`.
    fn wants_stream(&self, key: &StreamKey) -> bool {
        self.explicit_streams.contains(key)
            || self
                .wanted
                .values()
                .any(|source| of_a_stream(source) && source.stream_key.as_ref() == Some(key))
            || self.known.values().any(|source| {
                of_a_stream(source)
                    && source.stream_key.as_ref() == Some(key)
                    && source_tile_key(source)
                        .is_some_and(|tile| self.explicit_tiles.contains(&tile))
            })
    }

    /// A stream whose sources all went takes its grant with it: the backend ends it with them.
    fn forget_gone_streams(&mut self) {
        let gone: Vec<StreamKey> = self
            .grants
            .keys()
            .filter(|key| {
                !self.explicit_streams.contains(*key)
                    && !self.wanted.values().any(|source| {
                        of_a_stream(source) && source.stream_key.as_ref() == Some(*key)
                    })
            })
            .cloned()
            .collect();
        for key in gone {
            self.grants.remove(&key);
            self.asked_again.remove(&key);
        }
    }

    /// A Watch for every stream whose grant was asked for and not yet answered.
    pub fn unanswered(&self) -> Vec<Step> {
        self.grants
            .iter()
            .filter(|(_, grant)| matches!(grant, Grant::Asked))
            .map(|(key, _)| Step::Watch(key.clone()))
            .collect()
    }

    /// The backend granted us a watch of the stream `key` (op 13), whether we are still waiting
    /// for it or not: its sources get their sinks. A grant nothing wants any more is given back.
    pub fn granted(&mut self, key: &StreamKey) -> Vec<Step> {
        if self.left {
            return Vec::new();
        }
        if !self.wants_stream(key) {
            self.grants.remove(key);
            return vec![Step::StopWatching(key.clone())];
        }
        self.grants.insert(key.clone(), Grant::Granted);
        self.ensure()
    }

    /// The backend refused us a watch of the stream `key` (op 0): its sources get no sink, and
    /// it is not asked again until a new snapshot lists the channel.
    pub fn refused(&mut self, key: &StreamKey, reason: String) {
        if self.wants_stream(key) {
            self.grants.insert(key.clone(), Grant::Refused(reason));
        } else {
            self.grants.remove(key);
        }
    }

    /// The node denied the sink of `source` for want of its stream's grant (revoked since, or
    /// not yet known to the node): the grant is asked again, once until a new snapshot. The sink
    /// itself is retried as any failed sink is, once the grant is in again.
    pub fn denied(&mut self, source: &NodeId) -> Vec<Step> {
        let Some(key) = self
            .wanted
            .get(source)
            .filter(|source| of_a_stream(source))
            .and_then(|source| source.stream_key.clone())
        else {
            return Vec::new();
        };
        if self.left
            || self.grants.get(&key) != Some(&Grant::Granted)
            || !self.asked_again.insert(key.clone())
        {
            return Vec::new();
        }
        self.grants.insert(key.clone(), Grant::Asked);
        vec![Step::Watch(key)]
    }

    /// A new snapshot lists the channel's sources again: every source gets a new budget, and a
    /// refused grant is asked again.
    pub fn snapshot(&mut self) {
        self.retries.clear();
        self.given_up.clear();
        self.grants
            .retain(|_, grant| !matches!(grant, Grant::Refused(_)));
        self.asked_again.clear();
    }

    /// The sink of `source` failed at `now` (after `failed` took it out): when it is made again.
    /// `retry`: false for a failure no retry fixes (its source is gone).
    ///
    /// Remote microphone sinks retry every 30 s after the initial fast retries rather than staying
    /// silent until a new snapshot; video and stream sinks give up after the initial budget.
    pub fn retry(&mut self, source: &NodeId, now: Instant, retry: bool) -> Retry {
        let Some(wanted) = self.wanted.get(source) else {
            self.retries.remove(source);
            return Retry::No;
        };
        if !retry {
            self.retries.remove(source);
            return Retry::No;
        }
        let is_mic = wanted.kind == SourceType::Microphone;
        let attempts = self
            .retries
            .get(source)
            .map_or(0, |(attempts, _)| *attempts);
        match sink_retry_delay(attempts) {
            Some(delay) => {
                self.retries
                    .insert(source.clone(), (attempts + 1, Some(now + delay)));
                Retry::After {
                    attempt: attempts + 1,
                    delay,
                }
            }
            None if is_mic => {
                self.retries.insert(
                    source.clone(),
                    (attempts + 1, Some(now + MIC_SLOW_RETRY_DELAY)),
                );
                Retry::After {
                    attempt: attempts + 1,
                    delay: MIC_SLOW_RETRY_DELAY,
                }
            }
            None => {
                self.retries.remove(source);
                self.given_up.insert(source.clone());
                Retry::GaveUp { attempts }
            }
        }
    }

    /// When the next retry is due.
    pub fn retry_deadline(&self) -> Option<Instant> {
        self.retries.values().filter_map(|(_, at)| *at).min()
    }

    /// The retries due at `now`: a Create for each.
    pub fn due(&mut self, now: Instant) -> Vec<Step> {
        for (_, at) in self.retries.values_mut() {
            if at.is_some_and(|at| at <= now) {
                *at = None;
            }
        }
        self.ensure()
    }

    /// The CreateSink for `source` went out under `ticket`.
    pub fn creating(&mut self, source: NodeId, ticket: Ticket) {
        self.sinks.insert(source, Sink::Creating(ticket));
    }

    /// A CreateSink was answered with the new sink `node`.
    pub fn landed(&mut self, ticket: Ticket, node: LocalId) -> Landed {
        let Some(source) = self.source_of(|sink| sink == Sink::Creating(ticket)) else {
            return Landed::Unknown;
        };
        match self.wanted.get(&source) {
            Some(wanted) => Landed::Start {
                owner: wanted.owner.clone(),
                source,
            },
            None => {
                self.sinks.remove(&source);
                Landed::Discard(node)
            }
        }
    }

    /// The sink of `source` is in the receiving session as `sink`, and its ConfigureSink went out
    /// under `ticket`.
    pub fn resuming(&mut self, source: NodeId, node: LocalId, sink: SinkId, ticket: Ticket) {
        self.sinks
            .insert(source, Sink::Resuming { node, sink, ticket });
    }

    /// Records a sink added to the receiving session while intentionally kept paused on the SFU
    /// (for example a video sink gated on E2EE `media_ready` or assigned `ViewRole::Hidden`).
    pub fn added_paused(&mut self, source: NodeId, node: LocalId, sink: SinkId) {
        self.retries.remove(&source);
        self.sinks.insert(source, Sink::Flowing { node, sink });
    }

    /// The receiving session has the sink of `source` under a new id: `sink`.
    pub fn renumbered(&mut self, source: &NodeId, sink: SinkId) {
        match self.sinks.get_mut(source) {
            Some(Sink::Resuming { sink: id, .. } | Sink::Flowing { sink: id, .. }) => *id = sink,
            Some(Sink::Creating(_)) | None => {}
        }
    }

    /// Video can be shown again: the sinks of video sources that failed meanwhile, those given up
    /// on among them, are no longer waited with. `ensure` makes them.
    pub fn forgive_video(&mut self) {
        for (node, source) in &self.wanted {
            if !source.kind.is_audio() {
                self.retries.remove(node);
                self.given_up.remove(node);
            }
        }
    }

    /// A ConfigureSink went through. Returns whether it was one of ours.
    pub fn resumed(&mut self, ticket: Ticket) -> bool {
        let Some(source) =
            self.source_of(|sink| matches!(sink, Sink::Resuming { ticket: t, .. } if t == ticket))
        else {
            return false;
        };
        if let Some((node, sink)) = self.sinks[&source].made() {
            self.retries.remove(&source);
            self.sinks.insert(source, Sink::Flowing { node, sink });
        }
        true
    }

    /// A CreateSink or ConfigureSink under `ticket` failed, or a sink could not join the
    /// receiving session. Its source keeps no sink until `retry` says when it gets one again.
    /// The source and the steps that undo the sink; `None` when the ticket is none of ours.
    pub fn failed(&mut self, ticket: Ticket) -> Option<(NodeId, Vec<Step>)> {
        let source = self.source_of(|sink| match sink {
            Sink::Creating(t) | Sink::Resuming { ticket: t, .. } => t == ticket,
            Sink::Flowing { .. } => false,
        })?;
        let sink = self.sinks.remove(&source)?;
        let steps = match sink.made() {
            Some((node, sink)) => vec![Step::Remove(sink), Step::Close(node)],
            None => Vec::new(),
        };
        Some((source, steps))
    }

    /// The node closed some of our nodes (Closed). A sink among them leaves the receiving session;
    /// the node needs no Close for it.
    pub fn closed(&mut self, nodes: &[LocalId]) -> Vec<Step> {
        let mut steps = Vec::new();
        for node in nodes {
            let gone = self.source_of(|sink| sink.made().is_some_and(|(local, _)| local == *node));
            if let Some(source) = gone
                && let Some((_, sink)) = self.sinks.remove(&source).and_then(Sink::made)
            {
                steps.push(Step::Remove(sink));
            }
        }
        steps
    }

    /// Leaving: every sink leaves the receiving session and is closed on the node. Nothing new
    /// is asked for or made after; the leave takes the stream grants back.
    pub fn close_all(&mut self) -> Vec<Step> {
        self.open = false;
        self.left = true;
        let mut steps = Vec::new();
        for sink in std::mem::take(&mut self.sinks).into_values() {
            if let Some((node, sink)) = sink.made() {
                steps.push(Step::Remove(sink));
                steps.push(Step::Close(node));
            }
        }
        steps
    }

    /// The sources with a sink in the receiving session, flowing or about to.
    pub fn receiving(&self) -> usize {
        self.sinks
            .values()
            .filter(|sink| sink.made().is_some())
            .count()
    }

    fn source_of(&self, matches: impl Fn(Sink) -> bool) -> Option<NodeId> {
        self.sinks
            .iter()
            .find(|(_, sink)| matches(**sink))
            .map(|(node, _)| node.clone())
    }
}

#[cfg(test)]
mod tests {
    use pylon_voice_signal::{RequestMatcher, StreamKey};

    use super::*;

    fn node(text: &str) -> NodeId {
        serde_json::from_value(serde_json::json!(text)).unwrap()
    }

    fn id(text: &str) -> Snowflake {
        Snowflake::parse(text).unwrap()
    }

    fn source(text: &str, owner: &str, kind: SourceType) -> Source {
        Source {
            node: node(text),
            owner: id(owner),
            kind,
            codec: None,
            stream_key: None,
            paused: false,
        }
    }

    fn mic(text: &str, owner: &str) -> Source {
        source(text, owner, SourceType::Microphone)
    }

    /// Distinct tickets, as the matcher hands them out.
    struct Tickets(RequestMatcher);

    impl Tickets {
        fn new() -> Self {
            Self(RequestMatcher::default())
        }

        fn next(&mut self) -> Ticket {
            self.0.sync().unwrap()
        }
    }

    const ME: &str = "100";

    /// Takes `source`'s sink through CreateSink and ConfigureSink to flowing.
    fn make(
        sinks: &mut Sinks,
        tickets: &mut Tickets,
        source: &str,
        local: u32,
        sink: u64,
    ) -> (LocalId, SinkId) {
        let create = tickets.next();
        sinks.creating(node(source), create);
        let Landed::Start { source: landed, .. } = sinks.landed(create, LocalId(local)) else {
            panic!("the sink should start");
        };
        let configure = tickets.next();
        sinks.resuming(landed, LocalId(local), SinkId(sink), configure);
        assert!(sinks.resumed(configure));
        (LocalId(local), SinkId(sink))
    }

    #[test]
    fn only_other_members_microphones_get_a_sink() {
        let me = id(ME);
        let mut sinks = Sinks::default();
        assert_eq!(sinks.open(), vec![]);
        let added = [
            mic("a:1", "200"),
            source("a:2", "200", SourceType::Webcam),
            source("a:3", "200", SourceType::Stream),
            source("a:4", "200", SourceType::StreamAudio),
            mic("b:1", ME),
        ];
        let steps: Vec<Step> = added.iter().flat_map(|s| sinks.add(s, &me)).collect();
        assert_eq!(steps, vec![Step::Create(node("a:1"))]);
    }

    #[test]
    fn other_members_video_sources_of_a_watched_kind_get_a_sink_too() {
        let me = id(ME);
        let mut sinks = Sinks::watching(vec![SourceType::Webcam]);
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        sinks.add(&source("a:2", "200", SourceType::Webcam), &me);
        assert_eq!(
            sinks.add(&source("a:3", "200", SourceType::Stream), &me),
            vec![]
        );
        assert_eq!(
            sinks.add(&source("b:2", ME, SourceType::Webcam), &me),
            vec![]
        );
        // Every wanted source without a sink yet.
        assert_eq!(
            sinks.ensure(),
            vec![Step::Create(node("a:1")), Step::Create(node("a:2"))]
        );
        assert_eq!(
            sinks.source(&node("a:2")).map(|s| s.kind),
            Some(SourceType::Webcam)
        );
    }

    fn key(text: &str) -> StreamKey {
        serde_json::from_value(serde_json::json!(text)).unwrap()
    }

    /// A source of the stream `stream`: its picture or its sound.
    fn of_stream(text: &str, owner: &str, kind: SourceType, stream: &str) -> Source {
        Source {
            stream_key: Some(key(stream)),
            ..source(text, owner, kind)
        }
    }

    /// The node refuses a sink on a stream, or on its sound, to a member the backend has not
    /// granted a watch of that stream ("not allowed to receive this source"). The grant is asked
    /// once for the stream as soon as one of its sources is seen, and their sinks only once it
    /// is granted.
    #[test]
    fn a_watched_stream_and_its_sound_are_asked_of_the_node_only_once_the_watch_is_granted() {
        let me = id(ME);
        let mut sinks = Sinks::watching(vec![SourceType::Stream]);
        sinks.open();
        let screen = key("200:3:screen");
        let share = of_stream("a:3", "200", SourceType::Stream, "200:3:screen");
        let sound = of_stream("a:4", "200", SourceType::StreamAudio, "200:3:screen");
        assert_eq!(
            sinks.add(&share, &me),
            vec![Step::Watch(screen.clone())],
            "the share's CreateSink"
        );
        assert_eq!(sinks.add(&sound, &me), vec![], "its sound's CreateSink");
        assert_eq!(sinks.ensure(), vec![]);
        assert_eq!(
            sinks.granted(&screen),
            vec![Step::Create(node("a:3")), Step::Create(node("a:4"))]
        );
        // A webcam needs no grant.
        let mut webcams = Sinks::watching(vec![SourceType::Webcam]);
        webcams.open();
        assert_eq!(
            webcams.add(&source("a:2", "200", SourceType::Webcam), &me),
            vec![Step::Create(node("a:2"))]
        );
    }

    #[test]
    fn the_grant_is_asked_before_the_transport_connects_and_its_sinks_come_once_both_are_there() {
        let me = id(ME);
        let mut sinks = Sinks::watching(vec![SourceType::Stream]);
        let screen = key("200:3:screen");
        assert_eq!(
            sinks.add(
                &of_stream("a:3", "200", SourceType::Stream, "200:3:screen"),
                &me
            ),
            vec![Step::Watch(screen.clone())]
        );
        assert_eq!(sinks.granted(&screen), vec![]);
        assert_eq!(sinks.open(), vec![Step::Create(node("a:3"))]);
    }

    #[test]
    fn a_refused_grant_gives_no_sink_and_is_asked_again_only_at_a_new_snapshot() {
        let me = id(ME);
        let mut sinks = Sinks::watching(vec![SourceType::Stream]);
        sinks.open();
        let screen = key("200:3:screen");
        sinks.add(
            &of_stream("a:3", "200", SourceType::Stream, "200:3:screen"),
            &me,
        );
        sinks.refused(&screen, "denied".into());
        assert_eq!(sinks.ensure(), vec![]);
        assert_eq!(sinks.due(Instant::now() + Duration::from_secs(60)), vec![]);
        // A repeated SourcesAdded asks nothing again either.
        assert_eq!(
            sinks.add(
                &of_stream("a:4", "200", SourceType::StreamAudio, "200:3:screen"),
                &me
            ),
            vec![]
        );
        sinks.snapshot();
        assert_eq!(sinks.ensure(), vec![Step::Watch(screen)]);
    }

    #[test]
    fn a_grant_that_comes_when_nothing_of_its_stream_is_wanted_is_given_back() {
        let me = id(ME);
        let mut sinks = Sinks::watching(vec![SourceType::Stream]);
        sinks.open();
        let screen = key("200:3:screen");
        sinks.add(
            &of_stream("a:3", "200", SourceType::Stream, "200:3:screen"),
            &me,
        );
        // The stream's last source went: its grant goes with it, and nothing is said for that.
        assert_eq!(sinks.remove(&node("a:3")), vec![]);
        assert_eq!(
            sinks.granted(&screen),
            vec![Step::StopWatching(screen.clone())]
        );
        // Nor is one granted to nobody's asking kept for a stream not in the channel.
        assert_eq!(
            sinks.granted(&key("300:1:screen")),
            vec![Step::StopWatching(key("300:1:screen"))]
        );
        // A stream whose sources come again is asked again.
        assert_eq!(
            sinks.add(
                &of_stream("a:5", "200", SourceType::Stream, "200:3:screen"),
                &me
            ),
            vec![Step::Watch(screen)]
        );
    }

    #[test]
    fn a_sink_the_node_denies_asks_for_the_grant_again_once_until_a_new_snapshot() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::watching(vec![SourceType::Stream]);
        sinks.open();
        let screen = key("200:3:screen");
        sinks.add(
            &of_stream("a:3", "200", SourceType::Stream, "200:3:screen"),
            &me,
        );
        assert_eq!(sinks.granted(&screen), vec![Step::Create(node("a:3"))]);
        let create = tickets.next();
        sinks.creating(node("a:3"), create);
        sinks.failed(create);
        assert_eq!(
            sinks.denied(&node("a:3")),
            vec![Step::Watch(screen.clone())]
        );
        assert_eq!(sinks.ensure(), vec![], "nothing is made while it is asked");
        assert_eq!(sinks.granted(&screen), vec![Step::Create(node("a:3"))]);
        let create = tickets.next();
        sinks.creating(node("a:3"), create);
        sinks.failed(create);
        assert_eq!(sinks.denied(&node("a:3")), vec![], "asked again once");
        sinks.snapshot();
        assert_eq!(sinks.denied(&node("a:3")), vec![Step::Watch(screen)]);
        // A microphone's denial asks nothing.
        sinks.add(&mic("c:1", "300"), &me);
        assert_eq!(sinks.denied(&node("c:1")), vec![]);
    }

    #[test]
    fn a_streams_source_without_its_key_gets_no_sink_and_leaving_asks_nothing_more() {
        let me = id(ME);
        let mut sinks = Sinks::watching(vec![SourceType::Stream]);
        sinks.open();
        assert_eq!(
            sinks.add(&source("a:3", "200", SourceType::Stream), &me),
            vec![]
        );
        assert_eq!(sinks.ensure(), vec![]);
        let screen = key("200:3:screen");
        sinks.add(
            &of_stream("a:4", "200", SourceType::StreamAudio, "200:3:screen"),
            &me,
        );
        assert_eq!(sinks.close_all(), vec![]);
        // Leaving takes every grant back with it: nothing is asked, made or given back after.
        assert_eq!(sinks.granted(&screen), vec![]);
        assert_eq!(
            sinks.add(
                &of_stream("a:5", "200", SourceType::Stream, "200:5:screen"),
                &me
            ),
            vec![]
        );
    }

    #[test]
    fn a_streams_sound_gets_a_sink_only_while_streams_are_watched() {
        let me = id(ME);
        let sound = of_stream("a:4", "200", SourceType::StreamAudio, "200:3:screen");
        let mut webcams = Sinks::watching(vec![SourceType::Webcam]);
        webcams.open();
        assert_eq!(webcams.add(&sound, &me), vec![]);
        let mut streams = Sinks::watching(vec![SourceType::Stream]);
        streams.open();
        assert_eq!(
            streams.add(&sound, &me),
            vec![Step::Watch(key("200:3:screen"))]
        );
        assert_eq!(
            streams.granted(&key("200:3:screen")),
            vec![Step::Create(node("a:4"))]
        );
        // Our own share's sound is not received.
        assert_eq!(
            streams.add(
                &of_stream("b:4", ME, SourceType::StreamAudio, "100:1:screen"),
                &me
            ),
            vec![]
        );
        assert_eq!(
            streams.source(&node("a:4")).map(|s| s.kind),
            Some(SourceType::StreamAudio)
        );
    }

    #[test]
    fn sources_known_before_the_transport_connects_get_their_sinks_when_it_does() {
        let me = id(ME);
        let mut sinks = Sinks::default();
        assert!(sinks.add(&mic("a:1", "200"), &me).is_empty());
        assert!(sinks.add(&mic("c:1", "300"), &me).is_empty());
        assert_eq!(
            sinks.open(),
            vec![Step::Create(node("a:1")), Step::Create(node("c:1"))]
        );
    }

    #[test]
    fn a_sink_being_made_is_asked_for_once_and_a_snapshot_asks_again_after_a_failure() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        assert_eq!(
            sinks.add(&mic("a:1", "200"), &me),
            vec![Step::Create(node("a:1"))]
        );
        let create = tickets.next();
        sinks.creating(node("a:1"), create);
        assert!(sinks.ensure().is_empty());
        // A repeated SourcesAdded asks for nothing new.
        assert!(sinks.add(&mic("a:1", "200"), &me).is_empty());
        assert_eq!(sinks.failed(create), Some((node("a:1"), vec![])));
        assert_eq!(sinks.ensure(), vec![Step::Create(node("a:1"))]);
        assert_eq!(sinks.failed(tickets.next()), None);
    }

    #[test]
    fn a_sink_flows_once_its_configure_goes_through() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let create = tickets.next();
        sinks.creating(node("a:1"), create);
        assert_eq!(sinks.landed(tickets.next(), LocalId(9)), Landed::Unknown);
        assert_eq!(
            sinks.landed(create, LocalId(9)),
            Landed::Start {
                source: node("a:1"),
                owner: id("200")
            }
        );
        let configure = tickets.next();
        sinks.resuming(node("a:1"), LocalId(9), SinkId(1), configure);
        assert_eq!(sinks.receiving(), 1);
        assert!(!sinks.resumed(tickets.next()));
        assert!(sinks.resumed(configure));
        assert!(sinks.ensure().is_empty());
    }

    #[test]
    fn a_refused_configure_takes_the_sink_out_and_closes_it() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let create = tickets.next();
        sinks.creating(node("a:1"), create);
        sinks.landed(create, LocalId(9));
        let configure = tickets.next();
        sinks.resuming(node("a:1"), LocalId(9), SinkId(1), configure);
        assert_eq!(
            sinks.failed(configure),
            Some((
                node("a:1"),
                vec![Step::Remove(SinkId(1)), Step::Close(LocalId(9))]
            ))
        );
        assert_eq!(sinks.receiving(), 0);
    }

    #[test]
    fn a_source_that_goes_while_its_sink_is_made_has_the_sink_discarded_when_it_lands() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let create = tickets.next();
        sinks.creating(node("a:1"), create);
        assert!(sinks.remove(&node("a:1")).is_empty());
        assert_eq!(
            sinks.landed(create, LocalId(9)),
            Landed::Discard(LocalId(9))
        );
        assert!(sinks.ensure().is_empty());
        assert_eq!(sinks.receiving(), 0);
    }

    #[test]
    fn a_removed_source_takes_its_sink_out_and_leaves_the_close_to_the_node() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let (_, sink) = make(&mut sinks, &mut tickets, "a:1", 9, 1);
        assert_eq!(sinks.remove(&node("a:1")), vec![Step::Remove(sink)]);
        // Its Closed after that finds nothing.
        assert!(sinks.closed(&[LocalId(9)]).is_empty());
        assert!(sinks.ensure().is_empty());
    }

    #[test]
    fn a_member_who_leaves_takes_only_their_own_sinks_and_leaves_the_close_to_the_node() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        sinks.add(&mic("c:1", "300"), &me);
        let (local, sink) = make(&mut sinks, &mut tickets, "a:1", 9, 1);
        make(&mut sinks, &mut tickets, "c:1", 10, 2);
        // No Close: the node closes the departed member's sinks itself.
        assert_eq!(sinks.member_left(&id("200")), vec![Step::Remove(sink)]);
        assert_eq!(sinks.receiving(), 1);
        // Its Closed after that finds nothing.
        assert!(sinks.closed(&[local]).is_empty());
        // The member coming back with a new microphone gets a new sink.
        assert_eq!(
            sinks.add(&mic("a2:1", "200"), &me),
            vec![Step::Create(node("a2:1"))]
        );
    }

    #[test]
    fn a_sink_the_node_closed_leaves_the_session_and_a_snapshot_asks_for_it_again() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let (local, sink) = make(&mut sinks, &mut tickets, "a:1", 9, 1);
        assert!(sinks.closed(&[LocalId(77)]).is_empty());
        assert_eq!(sinks.closed(&[local]), vec![Step::Remove(sink)]);
        assert_eq!(sinks.ensure(), vec![Step::Create(node("a:1"))]);
    }

    #[test]
    fn leaving_closes_every_sink_and_makes_no_more() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        sinks.add(&mic("c:1", "300"), &me);
        let (local, sink) = make(&mut sinks, &mut tickets, "a:1", 9, 1);
        // One still being made has nothing in the session or on the node to close yet.
        sinks.creating(node("c:1"), tickets.next());
        assert_eq!(
            sinks.close_all(),
            vec![Step::Remove(sink), Step::Close(local)]
        );
        assert!(sinks.add(&mic("d:1", "400"), &me).is_empty());
        assert!(sinks.ensure().is_empty());
    }

    #[test]
    fn a_failed_non_microphone_sink_is_made_again_three_times_then_left_until_a_new_snapshot() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::watching(vec![SourceType::Webcam]);
        let t0 = Instant::now();
        let ms = |ms: u64| t0 + Duration::from_millis(ms);
        sinks.open();
        sinks.add(&source("a:1", "200", SourceType::Webcam), &me);
        let mut now = t0;
        let mut waits = Vec::new();
        loop {
            let create = tickets.next();
            sinks.creating(node("a:1"), create);
            let (source, _) = sinks.failed(create).unwrap();
            match sinks.retry(&source, now, true) {
                Retry::After { attempt, delay } => {
                    waits.push((attempt, delay.as_millis()));
                    // Nothing is asked for until it is due.
                    assert!(sinks.ensure().is_empty());
                    assert_eq!(sinks.retry_deadline(), Some(now + delay));
                    assert!(sinks.due(now + delay - Duration::from_millis(1)).is_empty());
                    now += delay;
                    assert_eq!(sinks.due(now), vec![Step::Create(node("a:1"))]);
                }
                Retry::GaveUp { attempts } => {
                    assert_eq!(attempts, 3);
                    break;
                }
                Retry::No => panic!("a wanted source is retried"),
            }
        }
        assert_eq!(waits, vec![(1, 250), (2, 750), (3, 2000)]);
        assert_eq!(now, ms(3000));
        // Given up: the call goes on without it, and nothing asks again.
        assert!(sinks.ensure().is_empty());
        assert_eq!(sinks.retry_deadline(), None);
        // Until a new snapshot gives it a new budget.
        sinks.snapshot();
        assert_eq!(sinks.ensure(), vec![Step::Create(node("a:1"))]);
    }

    #[test]
    fn a_sink_that_flows_again_gets_its_whole_budget_back() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        let now = Instant::now();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let create = tickets.next();
        sinks.creating(node("a:1"), create);
        let (source, _) = sinks.failed(create).unwrap();
        assert!(matches!(
            sinks.retry(&source, now, true),
            Retry::After { attempt: 1, .. }
        ));
        sinks.due(now + Duration::from_secs(1));
        make(&mut sinks, &mut tickets, "a:1", 9, 1);
        let (_, sink) = (LocalId(9), SinkId(1));
        assert_eq!(sinks.closed(&[LocalId(9)]), vec![Step::Remove(sink)]);
        let create = tickets.next();
        sinks.creating(node("a:1"), create);
        let (source, _) = sinks.failed(create).unwrap();
        assert!(matches!(
            sinks.retry(&source, now, true),
            Retry::After { attempt: 1, .. }
        ));
    }

    #[test]
    fn a_sink_whose_source_is_gone_is_not_retried() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        let now = Instant::now();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let create = tickets.next();
        sinks.creating(node("a:1"), create);
        let (source, _) = sinks.failed(create).unwrap();
        assert_eq!(sinks.retry(&source, now, false), Retry::No);
        assert_eq!(sinks.retry_deadline(), None);
        // Its SourcesRemoved leaves nothing behind.
        assert!(sinks.remove(&node("a:1")).is_empty());
        assert!(sinks.ensure().is_empty());
        // A retry pending when its source goes is dropped with it.
        sinks.add(&mic("c:1", "300"), &me);
        let create = tickets.next();
        sinks.creating(node("c:1"), create);
        let (source, _) = sinks.failed(create).unwrap();
        assert!(matches!(
            sinks.retry(&source, now, true),
            Retry::After { .. }
        ));
        sinks.member_left(&id("300"));
        assert_eq!(sinks.retry_deadline(), None);
    }

    #[test]
    fn explicit_stream_watch_survives_codec_swap_and_sends_op_10_on_stop() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        let screen = key("200:3:screen");
        let share_h264 = of_stream("a:3", "200", SourceType::Stream, "200:3:screen");
        let sound = of_stream("a:4", "200", SourceType::StreamAudio, "200:3:screen");

        // Sources arrive before explicit watch: ignored until watched.
        assert!(sinks.add(&share_h264, &me).is_empty());
        assert!(sinks.add(&sound, &me).is_empty());

        // Explicit watch sends op 9, and grant creates both video and audio sinks.
        assert_eq!(
            sinks.watch_stream(screen.clone(), &me),
            vec![Step::Watch(screen.clone())]
        );
        assert_eq!(
            sinks.granted(&screen),
            vec![Step::Create(node("a:3")), Step::Create(node("a:4"))]
        );
        let (local_v, sink_v) = make(&mut sinks, &mut tickets, "a:3", 11, 1);
        let (local_a, sink_a) = make(&mut sinks, &mut tickets, "a:4", 12, 2);

        // Codec swap replaces a:3 with a:9 while keeping the stream grant without re-asking op 9.
        let share_vp9 = of_stream("a:9", "200", SourceType::Stream, "200:3:screen");
        assert_eq!(
            sinks.replace(&node("a:3"), &share_vp9, &me),
            vec![Step::Remove(sink_v), Step::Create(node("a:9"))]
        );
        let (local_v2, sink_v2) = make(&mut sinks, &mut tickets, "a:9", 13, 3);
        let _ = local_v;

        // Intent is preserved for session rebuilds.
        assert!(sinks.watched_streams().contains(&screen));

        // Stopping watch removes and closes both sinks and sends op 10.
        let stop_steps = sinks.stop_watching_stream(&screen);
        assert!(stop_steps.contains(&Step::Remove(sink_a)));
        assert!(stop_steps.contains(&Step::Close(local_a)));
        assert!(stop_steps.contains(&Step::Remove(sink_v2)));
        assert!(stop_steps.contains(&Step::Close(local_v2)));
        assert!(stop_steps.contains(&Step::StopWatching(screen)));
        assert!(sinks.watched_streams().is_empty());
    }

    #[test]
    fn clear_channel_drops_sinks_and_keeps_transport_open_for_new_channel() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let (_, sink) = make(&mut sinks, &mut tickets, "a:1", 9, 1);
        assert_eq!(sinks.clear_channel(), vec![Step::Remove(sink)]);
        assert_eq!(sinks.receiving(), 0);
        // New channel's mic gets a sink immediately without reopening the receive transport.
        assert_eq!(
            sinks.add(&mic("b:1", "300"), &me),
            vec![Step::Create(node("b:1"))]
        );
    }

    #[test]
    fn failed_remote_microphone_sink_retries_every_30s_after_initial_three_retries() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        let t0 = Instant::now();
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
        let mut now = t0;

        // Initial three fast retries: 250 ms, 750 ms, 2000 ms.
        for expected_ms in [250u64, 750, 2000] {
            let create = tickets.next();
            sinks.creating(node("a:1"), create);
            let (source, _) = sinks.failed(create).unwrap();
            let Retry::After { delay, .. } = sinks.retry(&source, now, true) else {
                panic!("expected fast retry for microphone sink");
            };
            assert_eq!(delay.as_millis() as u64, expected_ms);
            now += delay;
            assert_eq!(sinks.due(now), vec![Step::Create(node("a:1"))]);
        }

        // Fourth and fifth failures keep retrying every 30 s rather than staying silent.
        for expected_attempt in [4u32, 5] {
            let create = tickets.next();
            sinks.creating(node("a:1"), create);
            let (source, _) = sinks.failed(create).unwrap();
            assert_eq!(
                sinks.retry(&source, now, true),
                Retry::After {
                    attempt: expected_attempt,
                    delay: Duration::from_secs(30),
                }
            );
            assert_eq!(sinks.retry_deadline(), Some(now + Duration::from_secs(30)));
            assert!(
                sinks
                    .due(now + Duration::from_secs(30) - Duration::from_millis(1))
                    .is_empty()
            );
            now += Duration::from_secs(30);
            assert_eq!(sinks.due(now), vec![Step::Create(node("a:1"))]);
        }
    }
}
