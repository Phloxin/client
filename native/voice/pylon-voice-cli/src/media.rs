// The receiving side of the session: one receive transport, a pylon-media receiving session on
// it with encryption on, and a sink for each other member's microphone. The transport is made as
// the Electron client makes its receive transport (soup/index.js, `establishSession` and
// `connectTransport`): CreateTransport in the receiving direction, then ConnectTransport with the
// DTLS parameters of our end. Sinks are made once TransportConnected is in (see `sinks`).
//
// The receiving session runs its own thread and hands out std channels: its events are forwarded
// into a tokio channel by a thread of their own, for the session's loop; its packets go to the
// reporter's thread (`report`).

use std::{collections::HashMap, net::SocketAddr, path::PathBuf, sync::mpsc, time::Instant};

use pylon_media::{
    AudioSinkParams, ICE_RESTART_LIMIT, RecvEvent, RecvParams, RecvSession, SinkE2ee, SinkId,
    SourceBinding,
};
use pylon_voice_signal::{
    Create, Direction, LocalId, NodeId, Outcome, RemoteTransportParameters, Request,
    RequestMatcher, ServerMessage, Settled, SinkConfig, Snowflake, Source, Ticket,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, info, warn};

use pylon_voice_audio::Feeder;

use crate::{
    dial,
    e2ee::KeyChange,
    emit,
    path::{Change, Death, Flow, PathLoss, PathWatch, restart_settled},
    report::{Reporter, SinkInfo},
    sinks::{Landed, Retry, Sinks, Step},
};

/// The microphone's binding in the frame AAD (lib/e2ee/index.js, `SOURCE_TAG`).
const MICROPHONE_TAG: u8 = 1;

/// Where the receive transport stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    None,
    /// CreateTransport sent.
    Creating(Ticket),
    /// ConnectTransport sent for the transport `id`.
    Connecting {
        id: LocalId,
        ticket: Ticket,
    },
    Connected(LocalId),
    /// CloseTransport sent.
    Closing,
}

impl Transport {
    fn id(self) -> Option<LocalId> {
        match self {
            Transport::Connecting { id, .. } | Transport::Connected(id) => Some(id),
            _ => None,
        }
    }
}

pub struct Media {
    me: Snowflake,
    transport: Transport,
    sinks: Sinks,
    session: Option<RecvSession>,
    reporter: Option<Reporter>,
    /// The router's capabilities, from RoutingParams.
    router_capabilities: Option<Value>,
    /// Key changes from before the receiving session opened, applied when it opens.
    early_keys: Vec<KeyChange>,
    /// The receiving session's events, until the session's loop takes them.
    events: Option<UnboundedReceiver<RecvEvent>>,
    dump: Option<PathBuf>,
    /// Who each sink receives, for its lines.
    infos: HashMap<SinkId, SinkInfo>,
    /// Whether the transport's path is alive.
    path: PathWatch,
    /// The playback, with `--speaker`, until the reporter takes it.
    feeder: Option<Feeder>,
    /// Diagnostic: the address the transport's media goes to instead of the node's (a relay).
    media_via: Option<SocketAddr>,
}

impl Media {
    pub fn new(me: Snowflake, dump: Option<PathBuf>, feeder: Option<Feeder>) -> Self {
        Self {
            me,
            transport: Transport::None,
            sinks: Sinks::default(),
            session: None,
            reporter: None,
            router_capabilities: None,
            early_keys: Vec::new(),
            events: None,
            dump,
            infos: HashMap::new(),
            path: PathWatch::default(),
            feeder,
            media_via: None,
        }
    }

    /// Diagnostic: the transport's media goes to `via` instead of the node's address.
    pub fn with_media_via(mut self, via: Option<SocketAddr>) -> Self {
        self.media_via = via;
        self
    }

    pub fn set_router_capabilities(&mut self, capabilities: Value) {
        self.router_capabilities = Some(capabilities);
    }

    /// Asks for the receive transport.
    pub fn start(&mut self, matcher: &mut RequestMatcher) -> Result<(), String> {
        if self.transport != Transport::None {
            return Ok(());
        }
        let (ticket, _) = matcher
            .create(Create::Transport {
                direction: Direction::Receive,
            })
            .map_err(|error| format!("CreateTransport: {error}"))?;
        self.transport = Transport::Creating(ticket);
        Ok(())
    }

    /// The receiving session's events, once, after it opened.
    pub fn take_events(&mut self) -> Option<UnboundedReceiver<RecvEvent>> {
        self.events.take()
    }

    /// A settled request, if it is one of ours: `Ok(false)` when it isn't. An error ends the
    /// session: without the receive transport nothing can be received.
    pub fn settled(
        &mut self,
        settled: &Settled,
        matcher: &mut RequestMatcher,
        names: &HashMap<Snowflake, String>,
    ) -> Result<bool, String> {
        let ticket = settled.ticket;
        if self.path.is_restart(ticket) {
            let session = self.session.as_ref();
            restart_settled(&mut self.path, &settled.outcome, |ice| {
                session
                    .ok_or_else(|| "no receiving session".to_string())?
                    .restart_ice(ice, ICE_RESTART_LIMIT)
                    .map_err(|error| error.to_string())
            });
            return Ok(true);
        }
        match self.transport {
            Transport::Creating(t) if t == ticket => {
                self.transport_made(&settled.outcome, matcher)?;
                return Ok(true);
            }
            Transport::Connecting { id, ticket: t } if t == ticket => {
                match &settled.outcome {
                    Outcome::Answered(ServerMessage::TransportConnected { .. }) => {
                        info!(transport = %id, "receive transport connected");
                        emit(json!({ "event": "transport_connected", "transport": id }));
                        self.transport = Transport::Connected(id);
                        let steps = self.sinks.open();
                        self.take(steps, matcher);
                    }
                    other => return Err(format!("ConnectTransport failed: {other:?}")),
                }
                return Ok(true);
            }
            _ => {}
        }
        match &settled.outcome {
            Outcome::Answered(ServerMessage::Sink {
                node,
                rtp_parameters,
            }) => match self.sinks.landed(ticket, *node) {
                Landed::Unknown => Ok(false),
                Landed::Discard(node) => {
                    debug!(%node, "a sink whose source went while it was made: closing it");
                    self.take(vec![Step::Close(node)], matcher);
                    Ok(true)
                }
                Landed::Start { source, owner } => {
                    self.start_sink(ticket, *node, rtp_parameters, source, owner, matcher, names);
                    Ok(true)
                }
            },
            Outcome::Done if self.sinks.resumed(ticket) => Ok(true),
            outcome => match self.sinks.failed(ticket) {
                Some((source, steps)) => {
                    let gone = matches!(outcome, Outcome::Failed(error) if error.source_gone());
                    if gone {
                        debug!(?outcome, "a sink whose source is gone");
                    } else {
                        warn!(request = settled.request, outcome = ?outcome, "a sink failed");
                    }
                    self.take(steps, matcher);
                    let error = format!("{outcome:?}");
                    self.retry(&source, settled.request, &error, !gone);
                    Ok(true)
                }
                None => Ok(false),
            },
        }
    }

    /// After `source`'s sink failed in `request`: when it is made again, said on stdout. A sink
    /// whose retries are spent leaves its source unheard; the call goes on.
    fn retry(&mut self, source: &NodeId, request: &str, error: &str, retry: bool) {
        let decision = self.sinks.retry(source, Instant::now(), retry);
        let mut line = json!({
            "event": "sink_failed",
            "source": source,
            "request": request,
            "error": error,
        });
        match decision {
            Retry::After { attempt, delay } => {
                line["retry"] = json!(attempt);
                line["retry_in_ms"] = json!(delay.as_millis() as u64);
            }
            Retry::GaveUp { attempts } => {
                warn!(%source, attempts, "giving up on the sink until the next snapshot");
                line["gave_up_after"] = json!(attempts);
            }
            Retry::No => line["retry"] = json!(null),
        }
        emit(line);
    }

    /// When a failed sink is next made again.
    pub fn retry_deadline(&self) -> Option<Instant> {
        self.sinks.retry_deadline()
    }

    /// Makes again the sinks whose wait is over.
    pub fn retry_due(&mut self, matcher: &mut RequestMatcher) {
        let steps = self.sinks.due(Instant::now());
        self.take(steps, matcher);
    }

    /// A snapshot listed the channel's sources again: every source's sink gets a new budget.
    pub fn snapshot_seen(&mut self) {
        self.sinks.snapshot();
    }

    /// The Transport answer: opens the receiving session on it and connects the transport.
    fn transport_made(
        &mut self,
        outcome: &Outcome,
        matcher: &mut RequestMatcher,
    ) -> Result<(), String> {
        let Outcome::Answered(ServerMessage::Transport {
            transport,
            parameters,
        }) = outcome
        else {
            return Err(format!("CreateTransport failed: {outcome:?}"));
        };
        let router_rtp_capabilities = self
            .router_capabilities
            .clone()
            .ok_or("no RoutingParams before the receive transport")?;
        let (mut session, opened, events, packets) = RecvSession::open(RecvParams {
            router_rtp_capabilities,
            transport: dial::media_via(parameters, self.media_via),
            e2ee: true,
        })
        .map_err(|error| format!("the receiving session did not open: {error}"))?;
        for change in std::mem::take(&mut self.early_keys) {
            apply_key(&mut session, change);
        }
        self.reporter = Some(Reporter::start(
            packets,
            self.dump.clone(),
            self.feeder.take(),
        )?);
        self.events = Some(forward(events)?);
        self.session = Some(session);
        info!(transport = %transport, "receiving session open; connecting the transport");
        emit(json!({ "event": "transport", "transport": transport, "direction": "Receive" }));
        let ticket = matcher
            .request(Request::ConnectTransport {
                transport: *transport,
                transport_parameters: RemoteTransportParameters {
                    dtls_parameters: opened.dtls_parameters,
                },
            })
            .map_err(|error| format!("ConnectTransport: {error}"))?;
        self.path.connecting(Instant::now());
        self.transport = Transport::Connecting {
            id: *transport,
            ticket,
        };
        Ok(())
    }

    /// A sink the node made: into the receiving session, then started flowing.
    #[allow(clippy::too_many_arguments)]
    fn start_sink(
        &mut self,
        create: Ticket,
        node: LocalId,
        rtp_parameters: &Value,
        source: NodeId,
        owner: Snowflake,
        matcher: &mut RequestMatcher,
        names: &HashMap<Snowflake, String>,
    ) {
        let added = match (&mut self.session, owner.as_u64()) {
            (Some(session), Some(sender)) => session
                .add_audio_sink(AudioSinkParams {
                    rtp_parameters: rtp_parameters.clone(),
                    e2ee: Some(SinkE2ee {
                        sender,
                        source: SourceBinding {
                            tag: MICROPHONE_TAG,
                            stream_key: None,
                        },
                    }),
                })
                .map_err(|error| error.to_string()),
            (None, _) => Err("no receiving session".into()),
            (_, None) => Err(format!("the owner {owner} is no client id")),
        };
        let sink = match added {
            Ok(sink) => sink,
            Err(error) => {
                warn!(%source, %node, "the sink cannot be received: {error}");
                if let Some((_, steps)) = self.sinks.failed(create) {
                    self.take(steps, matcher);
                }
                self.take(vec![Step::Close(node)], matcher);
                self.retry(&source, "add_audio_sink", &error, true);
                return;
            }
        };
        let info = SinkInfo {
            sink,
            node,
            source: source.clone(),
            sender: owner.clone(),
            name: names.get(&owner).cloned(),
        };
        // Counted from its first packet, which can only come once ConfigureSink below is in.
        if let Some(reporter) = &self.reporter {
            reporter.add(info.clone());
        }
        emit(json!({
            "event": "sink_added",
            "sink": sink,
            "node": node,
            "source": source,
            "sender": owner,
            "name": info.name,
        }));
        self.infos.insert(sink, info);
        let resume = matcher.request_synced(Request::ConfigureSink {
            node,
            config: SinkConfig {
                paused: Some(false),
                ..SinkConfig::default()
            },
        });
        match resume {
            Ok(ticket) => self.sinks.resuming(source, node, sink, ticket),
            Err(error) => {
                warn!(%node, "ConfigureSink not sent: {error}");
                self.sinks.resuming(source.clone(), node, sink, create);
                if let Some((_, steps)) = self.sinks.failed(create) {
                    self.take(steps, matcher);
                }
                self.retry(&source, "ConfigureSink", &error.to_string(), true);
            }
        }
    }

    /// Takes the steps the sinks asked for.
    fn take(&mut self, steps: Vec<Step>, matcher: &mut RequestMatcher) {
        for step in steps {
            match step {
                Step::Create(source) => {
                    let Some(transport) = self.transport.id() else {
                        continue;
                    };
                    let create = Create::Sink {
                        transport,
                        source: source.clone(),
                        config: SinkConfig::default(),
                    };
                    match matcher.create(create) {
                        Ok((ticket, _)) => {
                            debug!(%source, "creating a sink");
                            self.sinks.creating(source, ticket);
                        }
                        Err(error) => warn!(%source, "CreateSink not sent: {error}"),
                    }
                }
                // Sent and forgotten: a sink the node already closed gets no answer.
                Step::Close(node) => {
                    if let Err(error) = matcher.notify(Request::Close { node }) {
                        debug!(%node, "Close not sent: {error}");
                    }
                }
                Step::Remove(sink) => {
                    if let Some(session) = &mut self.session
                        && let Err(error) = session.remove_sink(sink)
                    {
                        debug!(sink = sink.0, "remove_sink: {error}");
                    }
                    if let Some(reporter) = &self.reporter {
                        reporter.remove(sink);
                    }
                    let info = self.infos.remove(&sink);
                    emit(json!({
                        "event": "sink_removed",
                        "sink": sink,
                        "node": info.as_ref().map(|info| info.node),
                        "source": info.as_ref().map(|info| &info.source),
                        "sender": info.as_ref().map(|info| &info.sender),
                    }));
                }
            }
        }
    }

    // ─── The channel ─────────────────────────────────────────────

    pub fn sources_added(&mut self, sources: &[Source], matcher: &mut RequestMatcher) {
        for source in sources {
            let steps = self.sinks.add(source, &self.me);
            self.take(steps, matcher);
        }
    }

    pub fn sources_removed(&mut self, sources: &[Source], matcher: &mut RequestMatcher) {
        for source in sources {
            let steps = self.sinks.remove(&source.node);
            self.take(steps, matcher);
        }
    }

    pub fn members_left(&mut self, clients: &[Snowflake], matcher: &mut RequestMatcher) {
        for client in clients {
            let steps = self.sinks.member_left(client);
            self.take(steps, matcher);
        }
    }

    /// After a snapshot: a wanted source without a sink gets one.
    pub fn ensure(&mut self, matcher: &mut RequestMatcher) {
        let steps = self.sinks.ensure();
        self.take(steps, matcher);
    }

    /// Closed: our nodes the node closed.
    pub fn closed(&mut self, nodes: &[LocalId], matcher: &mut RequestMatcher) {
        let steps = self.sinks.closed(nodes);
        self.take(steps, matcher);
    }

    // ─── Keys and events ─────────────────────────────────────────

    pub fn key(&mut self, change: KeyChange) {
        match &mut self.session {
            Some(session) => apply_key(session, change),
            None => match change {
                KeyChange::Remove { sender, epoch } => self.early_keys.retain(|early| {
                    !matches!(early, KeyChange::Set(key) if key.sender == sender && key.epoch == epoch)
                }),
                set => self.early_keys.push(set),
            },
        }
    }

    /// One of the receiving session's events. `Err` with the reason when the session closed
    /// before we began to leave: nothing can be received any more, so staying in voice would only
    /// look like listening. The session closes only when asked to or when DTLS closes; a path
    /// whose ICE dies is the path watch's, which restarts it or gives it up (`path_lost`).
    pub fn event(&mut self, event: RecvEvent) -> Result<(), String> {
        let now = Instant::now();
        let change = match event {
            RecvEvent::Stats(stats) => {
                if let Some(reporter) = &self.reporter {
                    reporter.stats(stats);
                }
                None
            }
            RecvEvent::IceState(state) => {
                emit(json!({ "event": "media_ice", "state": format!("{state:?}") }));
                self.path.ice(state, now)
            }
            RecvEvent::Connected => {
                self.path.connected();
                emit(json!({ "event": "media_connected" }));
                None
            }
            RecvEvent::IceRestart(outcome) => {
                info!(?outcome, "receiving ICE restart ended");
                let mut line = serde_json::to_value(&outcome).unwrap_or_default();
                line["event"] = json!("media_ice_restart");
                emit(line);
                self.path.restart_ended(&outcome, now)
            }
            RecvEvent::RouteLost(lost) => {
                warn!(error = %lost.error, address_gone = lost.address_gone, "receiving: no route to the node");
                emit(json!({
                    "event": "media_route_lost",
                    "direction": "Receive",
                    "error": lost.error,
                    "address_gone": lost.address_gone,
                }));
                self.path.route_lost(lost.error, lost.address_gone, now)
            }
            RecvEvent::Error { message, fatal } => {
                warn!(fatal, "receiving session: {message}");
                emit(json!({ "event": "media_error", "message": message, "fatal": fatal }));
                None
            }
            RecvEvent::Closed(reason) => {
                info!(?reason, "receiving session closed");
                emit(json!({ "event": "media_closed", "reason": format!("{reason:?}") }));
                if self.transport != Transport::Closing {
                    return Err(format!(
                        "the receiving session closed while in the channel: {reason:?}"
                    ));
                }
                None
            }
        };
        if let Some(change) = change {
            emit(path_line("Receive", self.transport.id(), &change));
        }
        Ok(())
    }

    /// When the transport's path is next taken for lost if nothing changes.
    pub fn path_deadline(&self) -> Option<Instant> {
        self.path.deadline()
    }

    /// The receive transport and why its path is lost at `now`, if it is.
    pub fn path_lost(&self, now: Instant) -> Option<(Option<LocalId>, PathLoss)> {
        self.path.lost(now).map(|loss| (self.transport.id(), loss))
    }

    /// The receive transport's path, to restart.
    pub fn path(&mut self) -> (Option<LocalId>, &mut PathWatch) {
        (self.transport.id(), &mut self.path)
    }

    /// How the received media stands. A ready session always asks for its receive transport, so
    /// one not made yet is waited for too.
    pub fn flow(&self) -> Flow {
        match self.transport {
            Transport::None | Transport::Creating(_) => Flow::Waiting,
            Transport::Connecting { .. } | Transport::Connected(_) => self.path.flow(),
            Transport::Closing => Flow::Flowing,
        }
    }

    // ─── Leaving ─────────────────────────────────────────────────

    /// Closes every sink and the transport on the node. Returns the CloseTransport's ticket, to
    /// wait for.
    pub fn shutdown(&mut self, matcher: &mut RequestMatcher) -> Option<Ticket> {
        info!(
            sinks = self.sinks.receiving(),
            "closing the sinks and the receive transport"
        );
        self.path.stop();
        let steps = self.sinks.close_all();
        self.take(steps, matcher);
        let transport = self.transport.id()?;
        self.transport = Transport::Closing;
        matcher
            .request(Request::CloseTransport { transport })
            .inspect_err(|error| debug!("CloseTransport not sent: {error}"))
            .ok()
    }

    /// Stops the receiving session and waits for its threads. Its packets are counted and dumped
    /// to the last before the reporter ends. Hands back the playback, without this session's
    /// streams, for a new session to play through: the output device stays open.
    pub fn close(&mut self) -> Option<Feeder> {
        self.path.stop();
        if let Some(mut session) = self.session.take() {
            session.close();
        }
        let feeder = match self.reporter.take() {
            Some(mut reporter) => reporter.finish(),
            None => self.feeder.take(),
        };
        self.early_keys.clear();
        self.infos.clear();
        feeder
    }
}

fn apply_key(session: &mut RecvSession, change: KeyChange) {
    let result = match change {
        KeyChange::Set(key) => session.set_key(key.sender, key.format, key.epoch, key.key),
        KeyChange::Remove { sender, epoch } => session.remove_key(sender, epoch),
    };
    if let Err(error) = result {
        warn!("receive key not applied: {error}");
    }
}

/// The line that tells of a change of a transport's path going `direction` (Receive or Send).
pub(crate) fn path_line(direction: &str, transport: Option<LocalId>, change: &Change) -> Value {
    match change {
        Change::Dead { death, restart } => {
            let mut line = json!({
                "event": "media_path_dead",
                "direction": direction,
                "transport": transport,
                "cause": death.as_str(),
                // Which restart in a row the path gets, or none: lost.
                "restart": restart,
            });
            if let Death::Route(error) = death {
                line["error"] = json!(error);
            }
            line
        }
        Change::Back { after, restarted } => json!({
            "event": "media_path_back",
            "direction": direction,
            "transport": transport,
            "after_ms": after.as_millis() as u64,
            "restarted": restarted,
        }),
    }
}

/// Forwards the receiving session's events into a tokio channel, on a thread that blocks on them.
/// It ends once the session has closed.
pub(crate) fn forward<T: Send + 'static>(
    from: mpsc::Receiver<T>,
) -> Result<UnboundedReceiver<T>, String> {
    let (to, into): (UnboundedSender<T>, _) = unbounded_channel();
    std::thread::Builder::new()
        .name("pylon-voice-cli events".into())
        .spawn(move || {
            while let Ok(item) = from.recv() {
                if to.send(item).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| format!("event thread: {error}"))?;
    Ok(into)
}

#[cfg(test)]
mod tests {
    use pylon_voice_e2ee::{KEY_LEN, ReceiveKey};

    use super::*;

    fn set(sender: u64, epoch: u8) -> KeyChange {
        KeyChange::Set(ReceiveKey {
            sender,
            format: 1,
            epoch,
            key: [7; KEY_LEN],
        })
    }

    #[test]
    fn keys_from_before_the_session_opened_wait_and_a_removal_cancels_its_set() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.key(set(5, 1));
        media.key(set(5, 2));
        media.key(set(6, 1));
        media.key(KeyChange::Remove {
            sender: 5,
            epoch: 1,
        });
        assert_eq!(media.early_keys, vec![set(5, 2), set(6, 1)]);
    }

    #[test]
    fn a_receiving_session_that_closes_before_the_leave_ends_the_call() {
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        let lost = media.event(RecvEvent::Closed(pylon_media::CloseReason::Error));
        assert!(lost.unwrap_err().contains("closed while in the channel"));
        // Closing it ourselves is the leave going as it should.
        media.transport = Transport::Closing;
        assert_eq!(
            media.event(RecvEvent::Closed(pylon_media::CloseReason::Disconnected)),
            Ok(())
        );
    }

    #[test]
    fn the_receive_transport_is_asked_for_once() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.start(&mut matcher).unwrap();
        media.start(&mut matcher).unwrap();
        let sent = matcher.take_outgoing();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            sent[0],
            Request::CreateTransport {
                direction: Direction::Receive,
                ..
            }
        ));
    }

    #[test]
    fn a_refused_transport_ends_the_session() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        media.start(&mut matcher).unwrap();
        let Request::CreateTransport { new_transport, .. } = matcher.take_outgoing()[0].clone()
        else {
            unreachable!()
        };
        let refusal: ServerMessage = serde_json::from_value(json!({ "Error": {
            "object": { "Transport": new_transport.0 }, "code": "Internal", "message": "no"
        }}))
        .unwrap();
        matcher.handle(&refusal);
        let settled = matcher.take_settled();
        assert_eq!(settled.len(), 1);
        let ended = media.settled(&settled[0], &mut matcher, &HashMap::new());
        assert!(ended.is_err());
    }

    #[test]
    fn without_a_transport_leaving_has_nothing_to_close() {
        let mut matcher = RequestMatcher::default();
        let mut media = Media::new(Snowflake::parse("1").unwrap(), None, None);
        assert_eq!(media.shutdown(&mut matcher), None);
        assert!(matcher.take_outgoing().is_empty());
        media.close();
    }
}
