// Which of the channel's sources this client receives, and where each of its sinks stands. No I/O:
// every change returns the steps to take on the voice socket and in the receiving session, which
// the caller takes.
//
// Only other members' microphones get a sink, as soon as the receive transport is connected, as
// the Electron client receives every microphone the moment it exists. A sink goes through the
// Electron client's steps for audio (soup/index.js, `createSinkFor`): CreateSink; then the sink
// joins the receiving session before the node is asked to start it flowing (ConfigureSink with
// `paused: false`, since the node makes every sink paused), so its first packet is not dropped as
// unknown.
//
// A sink that fails (its CreateSink or ConfigureSink refused, or the receiving session not taking
// it) is made again after a short wait, as the Electron client retries a microphone's sink
// (`ensureAudioSink`): 250 ms, 750 ms, then 2 s (`life::SINK_RETRY_DELAYS`). After that its source
// goes without a sink until a new snapshot lists it again; the call goes on. A sink refused
// because its source is gone is not retried: the SourcesRemoved is on its way.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use pylon_media::SinkId;
use pylon_voice_signal::{
    LocalId, NodeId, Snowflake, Source, SourceType, Ticket, life::sink_retry_delay,
};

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
    /// Other members' microphones, by source, with their owner.
    mics: BTreeMap<NodeId, Snowflake>,
    /// Our sink of each source that has one, in whatever state.
    sinks: BTreeMap<NodeId, Sink>,
    /// The receive transport is connected, so sinks can be made.
    open: bool,
    /// Sources whose sink failed: retries made so far, and when the next is due (`None` once it
    /// is under way).
    retries: BTreeMap<NodeId, (u32, Option<Instant>)>,
    /// Sources whose retries are spent.
    given_up: BTreeSet<NodeId>,
}

impl Sinks {
    /// Whether this client receives `source`: another member's microphone. Webcams, streams and
    /// a stream's sound are not received.
    pub fn wants(source: &Source, me: &Snowflake) -> bool {
        source.kind == SourceType::Microphone && &source.owner != me
    }

    /// A source came into the channel.
    pub fn add(&mut self, source: &Source, me: &Snowflake) -> Vec<Step> {
        if !Self::wants(source, me) {
            return Vec::new();
        }
        self.mics.insert(source.node.clone(), source.owner.clone());
        self.ensure()
    }

    /// A source left the channel. The node closes our sink of it on its own, so only the
    /// receiving session lets go of it. A sink still being made is discarded when it lands.
    pub fn remove(&mut self, node: &NodeId) -> Vec<Step> {
        self.mics.remove(node);
        self.retries.remove(node);
        self.given_up.remove(node);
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
        let theirs: Vec<NodeId> = self
            .mics
            .iter()
            .filter(|(_, of)| *of == owner)
            .map(|(node, _)| node.clone())
            .collect();
        let mut steps = Vec::new();
        for node in theirs {
            self.mics.remove(&node);
            self.retries.remove(&node);
            self.given_up.remove(&node);
            if let Some((_, sink)) = self.sinks.get(&node).and_then(|sink| sink.made()) {
                self.sinks.remove(&node);
                steps.push(Step::Remove(sink));
            }
        }
        steps
    }

    /// The receive transport is connected: every wanted source gets its sink.
    pub fn open(&mut self) -> Vec<Step> {
        self.open = true;
        self.ensure()
    }

    /// A Create for every wanted source without a sink, once the transport is connected. A
    /// snapshot repeats the sources: one whose sink was lost gets a new one here.
    pub fn ensure(&self) -> Vec<Step> {
        if !self.open {
            return Vec::new();
        }
        self.mics
            .keys()
            .filter(|node| !self.sinks.contains_key(*node))
            .filter(|node| !self.given_up.contains(*node))
            .filter(|node| !matches!(self.retries.get(*node), Some((_, Some(_)))))
            .map(|node| Step::Create(node.clone()))
            .collect()
    }

    /// A new snapshot lists the channel's sources again: every source gets a new budget.
    pub fn snapshot(&mut self) {
        self.retries.clear();
        self.given_up.clear();
    }

    /// The sink of `source` failed at `now` (after `failed` took it out): when it is made again.
    /// `retry`: false for a failure no retry fixes (its source is gone).
    pub fn retry(&mut self, source: &NodeId, now: Instant, retry: bool) -> Retry {
        if !retry || !self.mics.contains_key(source) {
            self.retries.remove(source);
            return Retry::No;
        }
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
        match self.mics.get(&source) {
            Some(owner) => Landed::Start {
                owner: owner.clone(),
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
    /// is made after.
    pub fn close_all(&mut self) -> Vec<Step> {
        self.open = false;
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
    use pylon_voice_signal::RequestMatcher;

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
    fn a_failed_sink_is_made_again_three_times_then_left_until_a_new_snapshot() {
        let me = id(ME);
        let mut tickets = Tickets::new();
        let mut sinks = Sinks::default();
        let t0 = Instant::now();
        let ms = |ms: u64| t0 + Duration::from_millis(ms);
        sinks.open();
        sinks.add(&mic("a:1", "200"), &me);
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
}
