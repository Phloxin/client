// The voice socket's wire format, answer matching and channel state, held to the same JSON vectors
// as the JS client's protocol.test.mjs, so the two implementations agree on the wire. A few JS
// vectors carry bodies the node never sends (a Webcam kind without its codec, a group Commit
// without its bytes); here they carry what the node sends.

use std::{
    collections::HashMap,
    num::NonZeroU8,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use pylon_voice_signal::{
    ChannelSnapshot, ChannelSource, CloseAction, CloseCode, Create, DecodeError, Direction,
    ErrorCode, ErrorObject, EventCursor, GroupRequest, Handled, LocalId, MatcherError, NodeId,
    Outcome, RemoteTransportParameters, Request, RequestError, RequestMatcher, ServerMessage,
    SinkConfig, SinkLayers, Snowflake, Socket, SourceType, SpeakingFlags, StreamKey, Ticket,
    TransportParameters, VideoCodec, VoiceChannelState, VoiceProtocolError, VoiceRequestError,
    classify_close,
    codec::{
        is_h264_high_profile_level_id, video_codec_for_mime, video_codec_mime, video_codec_of,
        video_codec_of_rtp_parameters,
    },
    decode_event, decode_frame, decode_message,
    events::{VoiceTicketError, voice_ticket_error},
};
use serde_json::{Value, json};

// ─── Helpers ─────────────────────────────────────────────────────

const SEND: LocalId = LocalId(90);
const RECEIVE: LocalId = LocalId(91);

/// Another client's source, as the server names it: "<owner's session>:<its LocalId>".
fn remote(local: u32) -> NodeId {
    serde_json::from_value(json!(format!("7318226815121408:{local}"))).unwrap()
}

fn node(text: &str) -> NodeId {
    serde_json::from_value(json!(text)).unwrap()
}

fn key(text: &str) -> StreamKey {
    serde_json::from_value(json!(text)).unwrap()
}

fn snowflake(text: &str) -> Snowflake {
    Snowflake::parse(text).unwrap()
}

fn snowflakes(ids: &[&str]) -> Vec<Snowflake> {
    ids.iter().map(|id| snowflake(id)).collect()
}

fn codecs() -> Value {
    json!({ "allowed": ["Av1", "Vp9", "H264", "Vp8"], "preferred": "Av1" })
}

fn to_value(request: &Request) -> Value {
    serde_json::from_str(&request.to_json()).unwrap()
}

fn snapshot(value: Value) -> ChannelSnapshot {
    serde_json::from_value(value).unwrap()
}

fn channel_source(value: Value) -> ChannelSource {
    serde_json::from_value(value).unwrap()
}

fn create_sink(transport: LocalId, source: NodeId) -> Create {
    Create::Sink {
        transport,
        source,
        config: SinkConfig::default(),
    }
}

fn create_source(transport: LocalId, kind: SourceType, stream_key: Option<&str>) -> Create {
    Create::Source {
        transport,
        kind,
        rtp_parameters: json!({}),
        replaces: None,
        stream_key: stream_key.map(key),
    }
}

fn configure_sink(node: u32, config: SinkConfig) -> Request {
    Request::ConfigureSink {
        node: LocalId(node),
        config,
    }
}

fn paused(paused: bool) -> SinkConfig {
    SinkConfig {
        paused: Some(paused),
        ..SinkConfig::default()
    }
}

fn connect(transport: LocalId, dtls: Value) -> Request {
    Request::ConnectTransport {
        transport,
        transport_parameters: RemoteTransportParameters {
            dtls_parameters: dtls,
        },
    }
}

/// A matcher with a clock the test moves, every frame it sent, and every request it settled.
struct Harness {
    matcher: RequestMatcher,
    now: Arc<Mutex<Instant>>,
    sent: Vec<Value>,
    settled: HashMap<Ticket, Outcome>,
    protocol_errors: Vec<VoiceProtocolError>,
}

impl Harness {
    fn new() -> Self {
        Self::with_timeout(Duration::from_secs(15))
    }

    fn with_timeout(timeout: Duration) -> Self {
        let now = Arc::new(Mutex::new(Instant::now()));
        let clock = now.clone();
        Self {
            matcher: RequestMatcher::with_clock(timeout, Arc::new(move || *clock.lock().unwrap())),
            now,
            sent: Vec::new(),
            settled: HashMap::new(),
            protocol_errors: Vec::new(),
        }
    }

    fn advance(&self, by: Duration) -> Instant {
        let mut now = self.now.lock().unwrap();
        *now += by;
        *now
    }

    /// Every frame sent so far, oldest first.
    fn sent(&mut self) -> &mut Vec<Value> {
        for request in self.matcher.take_outgoing() {
            self.sent.push(to_value(&request));
        }
        &mut self.sent
    }

    fn clear_sent(&mut self) {
        self.sent().clear();
    }

    /// Hands the matcher one server message. True when it was consumed as an answer (an
    /// unexpected one included), false when it is the caller's to apply.
    fn reply(&mut self, raw: Value) -> bool {
        let message = decode_event(raw).unwrap();
        match self.matcher.handle(&message) {
            Handled::Answer => true,
            Handled::Unexpected(error) => {
                self.protocol_errors.push(error);
                true
            }
            Handled::Event => false,
        }
    }

    /// How `ticket` settled, `None` while it waits.
    fn outcome(&mut self, ticket: Ticket) -> Option<Outcome> {
        for settled in self.matcher.take_settled() {
            assert!(
                self.settled
                    .insert(settled.ticket, settled.outcome)
                    .is_none(),
                "a request settles once"
            );
        }
        self.settled.get(&ticket).cloned()
    }

    fn answer(&mut self, ticket: Ticket) -> Value {
        match self.outcome(ticket) {
            Some(Outcome::Answered(message)) => message_value(&message),
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    fn done(&mut self, ticket: Ticket) {
        assert_eq!(self.outcome(ticket), Some(Outcome::Done));
    }

    fn failure(&mut self, ticket: Ticket) -> VoiceRequestError {
        match self.outcome(ticket) {
            Some(Outcome::Failed(error)) => error,
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    fn create(&mut self, create: Create) -> Ticket {
        self.matcher.create(create).unwrap().0
    }
}

/// An answer's body, for comparing with the JS vectors.
fn message_value(message: &ServerMessage) -> Value {
    match message {
        ServerMessage::RoutingParams {
            router_capabilities,
        } => json!({ "router_capabilities": router_capabilities }),
        ServerMessage::Channel(snapshot) => json!({
            "channel_id": snapshot.channel_id,
            "clients": snapshot.clients,
            "speakers": snapshot.speakers,
            "sources": snapshot.sources.len(),
        }),
        ServerMessage::Done { callback } => json!({ "callback": callback }),
        ServerMessage::Transport {
            transport,
            parameters,
        } => json!({ "transport": transport, "parameters": parameters }),
        ServerMessage::TransportConnected { transport }
        | ServerMessage::TransportClosed { transport } => json!({ "transport": transport }),
        ServerMessage::IceRestarted {
            transport,
            ice_parameters,
        } => json!({ "transport": transport, "ice_parameters": ice_parameters }),
        ServerMessage::Source { node, kind } => json!({ "node": node, "kind": kind }),
        ServerMessage::Sink {
            node,
            rtp_parameters,
        } => json!({ "node": node, "rtp_parameters": rtp_parameters }),
        other => panic!("not an answer: {other:?}"),
    }
}

// ─── Requests ────────────────────────────────────────────────────

#[test]
fn requests_encode_as_externally_tagged_enums_with_local_id_numbers_and_node_id_strings() {
    assert_eq!(
        to_value(&Request::Identify { ticket: "t".into() }),
        json!({ "Identify": { "ticket": "t" } })
    );
    assert_eq!(
        to_value(&Request::Sync {
            callback: LocalId(12)
        }),
        json!({ "Sync": { "callback": 12 } })
    );
    assert_eq!(
        to_value(&Request::SetCapabilities {
            capabilities: json!({ "codecs": [] }),
            e2ee_formats: vec![1]
        }),
        json!({ "SetCapabilities": { "capabilities": { "codecs": [] }, "e2ee_formats": [1] } })
    );
    assert_eq!(
        to_value(&Request::Group(GroupRequest::Ready { epoch: 3 })),
        json!({ "Group": { "Ready": { "epoch": 3 } } })
    );
    assert_eq!(
        to_value(&Request::RequestKeyFrame { node: LocalId(5) }),
        json!({ "RequestKeyFrame": { "node": 5 } })
    );
    // The session id is a snowflake string, echoed as the Session message sent it; last_seq is
    // the highest seq received, 0 if none.
    assert_eq!(
        to_value(&Request::Resume {
            session: snowflake("175928847299117063"),
            resume_token: "tok".into(),
            last_seq: 409
        }),
        json!({ "Resume": { "session": "175928847299117063", "resume_token": "tok", "last_seq": 409 } })
    );
    assert_eq!(
        to_value(&Request::Resume {
            session: snowflake("1"),
            resume_token: "tok".into(),
            last_seq: 0
        }),
        json!({ "Resume": { "session": "1", "resume_token": "tok", "last_seq": 0 } })
    );
    assert_eq!(
        to_value(&Request::RestartIce { transport: RECEIVE }),
        json!({ "RestartIce": { "transport": 91 } })
    );
    assert_eq!(
        to_value(&connect(SEND, json!({ "role": "client" }))),
        json!({ "ConnectTransport": {
            "transport": 90,
            "transport_parameters": { "dtlsParameters": { "role": "client" } }
        } })
    );
    // Microphone and Webcam never carry a stream key.
    assert_eq!(
        to_value(&create_source(SEND, SourceType::Microphone, None).into_request(LocalId(1))),
        json!({ "CreateSource": {
            "new_node": 1, "transport": 90, "kind": "Microphone",
            "rtp_parameters": {}, "replaces": null, "stream_key": null
        } })
    );
    assert_eq!(
        to_value(
            &create_source(SEND, SourceType::Stream, Some("1:2:abc")).into_request(LocalId(2))
        ),
        json!({ "CreateSource": {
            "new_node": 2, "transport": 90, "kind": "Stream",
            "rtp_parameters": {}, "replaces": null, "stream_key": "1:2:abc"
        } })
    );
    // A replacement may leave the key out: it inherits its predecessor's.
    let replacement = Create::Source {
        transport: SEND,
        kind: SourceType::Stream,
        rtp_parameters: json!({ "codecs": [] }),
        replaces: Some(LocalId(4)),
        stream_key: None,
    };
    assert_eq!(
        to_value(&replacement.into_request(LocalId(5))),
        json!({ "CreateSource": {
            "new_node": 5, "transport": 90, "kind": "Stream",
            "rtp_parameters": { "codecs": [] }, "replaces": 4, "stream_key": null
        } })
    );
    assert_eq!(
        create_sink(RECEIVE, remote(3))
            .into_request(LocalId(6))
            .to_json(),
        r#"{"CreateSink":{"new_node":6,"transport":91,"source":"7318226815121408:3"}}"#
    );
    assert_eq!(
        Request::Close { node: LocalId(0) }.to_json(),
        r#"{"Close":{"node":0}}"#
    );
}

#[test]
fn sink_config_is_flattened_into_create_sink_and_configure_sink() {
    let sink = Create::Sink {
        transport: RECEIVE,
        source: remote(3),
        config: paused(false),
    };
    assert_eq!(
        to_value(&sink.into_request(LocalId(6))),
        json!({ "CreateSink": {
            "new_node": 6, "transport": 91, "source": "7318226815121408:3", "paused": false
        } })
    );
    assert_eq!(
        to_value(&configure_sink(7, paused(false))),
        json!({ "ConfigureSink": { "node": 7, "paused": false } })
    );
    let everything = SinkConfig {
        layers: Some(SinkLayers {
            spatial: 1,
            temporal: Some(2),
        }),
        priority: NonZeroU8::new(2),
        paused: Some(true),
    };
    assert_eq!(
        to_value(&configure_sink(7, everything)),
        json!({ "ConfigureSink": {
            "node": 7, "layers": { "spatial": 1, "temporal": 2 }, "priority": 2, "paused": true
        } })
    );
    // Nothing to change is still a valid (no-op) ConfigureSink.
    assert_eq!(
        configure_sink(7, SinkConfig::default()).to_json(),
        r#"{"ConfigureSink":{"node":7}}"#
    );
}

#[test]
fn sink_config_leaves_out_what_it_does_not_set() {
    assert_eq!(
        serde_json::to_value(SinkConfig::default()).unwrap(),
        json!({})
    );
    // temporal is optional on the server (Option<u8>); null means "unset".
    let layers = SinkConfig {
        layers: Some(SinkLayers {
            spatial: 0,
            temporal: None,
        }),
        ..SinkConfig::default()
    };
    assert_eq!(
        serde_json::to_value(layers).unwrap(),
        json!({ "layers": { "spatial": 0, "temporal": null } })
    );
}

#[test]
fn set_source_paused_carries_a_boolean_pause() {
    for paused in [true, false] {
        assert_eq!(
            to_value(&Request::SetSourcePaused {
                node: LocalId(5),
                paused
            }),
            json!({ "SetSourcePaused": { "node": 5, "paused": paused } })
        );
    }
}

#[test]
fn the_transport_requests_serialize_as_the_node_reads_them() {
    assert_eq!(
        Create::Transport {
            direction: Direction::Send
        }
        .into_request(LocalId(1))
        .to_json(),
        r#"{"CreateTransport":{"new_transport":1,"direction":"Send"}}"#
    );
    assert_eq!(
        Create::Transport {
            direction: Direction::Receive
        }
        .into_request(LocalId(2))
        .to_json(),
        r#"{"CreateTransport":{"new_transport":2,"direction":"Receive"}}"#
    );
    assert_eq!(
        connect(LocalId(1), json!({ "role": "client", "fingerprints": [] })).to_json(),
        r#"{"ConnectTransport":{"transport":1,"transport_parameters":{"dtlsParameters":{"fingerprints":[],"role":"client"}}}}"#
    );
    assert_eq!(
        Request::RestartIce {
            transport: LocalId(1)
        }
        .to_json(),
        r#"{"RestartIce":{"transport":1}}"#
    );
    assert_eq!(
        Request::CloseTransport {
            transport: LocalId(1)
        }
        .to_json(),
        r#"{"CloseTransport":{"transport":1}}"#
    );
    let webcam = Create::Source {
        transport: LocalId(1),
        kind: SourceType::Webcam,
        rtp_parameters: json!({ "codecs": [] }),
        replaces: None,
        stream_key: None,
    };
    assert_eq!(
        webcam.into_request(LocalId(3)).to_json(),
        r#"{"CreateSource":{"new_node":3,"transport":1,"kind":"Webcam","rtp_parameters":{"codecs":[]},"replaces":null,"stream_key":null}}"#
    );
    let sink = Create::Sink {
        transport: LocalId(2),
        source: node("7318226815121408:3"),
        config: paused(false),
    };
    assert_eq!(
        sink.into_request(LocalId(4)).to_json(),
        r#"{"CreateSink":{"new_node":4,"transport":2,"source":"7318226815121408:3","paused":false}}"#
    );
}

// ─── Decoding ────────────────────────────────────────────────────

#[test]
fn decode_message_handles_unit_struct_and_newtype_variants() {
    // No top-level message is a unit variant today, but serde would send one as a bare string.
    assert_eq!(
        decode_message(r#""Unit""#).unwrap(),
        ServerMessage::Unknown {
            name: "Unit".into(),
            data: None
        }
    );
    assert_eq!(
        decode_message(r#"{"Done":{"callback":7}}"#).unwrap(),
        ServerMessage::Done {
            callback: LocalId(7)
        }
    );
    assert_eq!(
        decode_message(r#"{"Error":{"object":"Session","code":"InvalidState","message":"x"}}"#)
            .unwrap(),
        ServerMessage::Error(RequestError {
            object: ErrorObject::Session,
            code: ErrorCode::InvalidState,
            message: "x".into()
        })
    );
    assert_eq!(
        decode_message(r#"{"a":1,"b":2}"#),
        Err(DecodeError::NotTagged)
    );
    assert_eq!(decode_message("42"), Err(DecodeError::NotTagged));
    assert!(matches!(
        decode_message("not json"),
        Err(DecodeError::Json(_))
    ));
}

#[test]
fn server_frames_are_seq_ev_envelopes_and_only_session_and_resumed_have_no_seq() {
    let session =
        decode_frame(r#"{"ev":{"Session":{"id":"175928847299117063","resume_token":"t"}}}"#)
            .unwrap();
    assert_eq!(session.seq, None);
    assert_eq!(
        session.message,
        ServerMessage::Session {
            id: snowflake("175928847299117063"),
            resume_token: "t".into()
        }
    );
    let resumed = decode_frame(r#"{"ev":{"Resumed":{"resume_token":"u"}}}"#).unwrap();
    assert_eq!(resumed.seq, None);
    assert_eq!(
        resumed.message,
        ServerMessage::Resumed {
            resume_token: "u".into()
        }
    );
    let routing =
        decode_frame(r#"{"seq":1,"ev":{"RoutingParams":{"router_capabilities":{}}}}"#).unwrap();
    assert_eq!(routing.seq, Some(1));
    assert_eq!(
        routing.message,
        ServerMessage::RoutingParams {
            router_capabilities: json!({})
        }
    );
    let group =
        decode_frame(r#"{"seq":412,"ev":{"Group":{"Commit":{"epoch":3,"commit":"AA=="}}}}"#)
            .unwrap();
    assert_eq!(group.seq, Some(412));
    assert_eq!(group.message.name(), "Group");

    // A bare message (the pre-envelope wire) is not a frame.
    assert_eq!(
        decode_frame(r#"{"Done":{"callback":7}}"#),
        Err(DecodeError::NotEnvelope)
    );
    assert_eq!(decode_frame("null"), Err(DecodeError::NotEnvelope));
    // A handshake frame with a seq, or any other without a valid one, can't be placed.
    assert!(matches!(
        decode_frame(r#"{"seq":3,"ev":{"Resumed":{"resume_token":"u"}}}"#),
        Err(DecodeError::HandshakeSeq { .. })
    ));
    for bad in [
        r#"{"ev":{"Done":{"callback":7}}}"#,
        r#"{"seq":0,"ev":{"Done":{"callback":7}}}"#,
        r#"{"seq":"5","ev":{"Done":{"callback":7}}}"#,
    ] {
        assert!(
            matches!(decode_frame(bad), Err(DecodeError::NoSeq { .. })),
            "{bad}"
        );
    }
    assert_eq!(
        decode_frame(r#"{"seq":5,"ev":{"a":1,"b":2}}"#),
        Err(DecodeError::NotTagged)
    );
}

#[test]
fn a_known_message_with_a_body_the_server_never_sends_is_an_error() {
    assert!(matches!(
        decode_frame(r#"{"seq":2,"ev":{"Group":{"Commit":{"epoch":3}}}}"#),
        Err(DecodeError::Body { name, .. }) if name == "Group"
    ));
    assert!(matches!(
        decode_message(r#"{"Done":{"callback":"7"}}"#),
        Err(DecodeError::Body { .. })
    ));
}

#[test]
fn the_event_cursor_applies_each_seq_once_and_remembers_the_highest() {
    let mut cursor = EventCursor::default();
    assert_eq!(cursor.last_seq(), 0);
    assert!(cursor.accept(1));
    assert!(cursor.accept(2));
    assert_eq!(cursor.last_seq(), 2);
    // A duplicate between the node's queue and the replay, or an older frame.
    assert!(!cursor.accept(2));
    assert!(!cursor.accept(1));
    assert_eq!(cursor.last_seq(), 2);
    // A gap isn't the cursor's to judge; it moves on.
    assert!(cursor.accept(5));
    assert_eq!(cursor.last_seq(), 5);
    // Resuming at 4 with 5 and 6 already queued: the replay of 5..9 only adds 7..9.
    let mut resumed = EventCursor::new(4);
    let applied: Vec<u64> = [5, 6, 5, 6, 7, 8, 9, 10]
        .into_iter()
        .filter(|&seq| resumed.accept(seq))
        .collect();
    assert_eq!(applied, [5, 6, 7, 8, 9, 10]);
}

// ─── Matching answers ────────────────────────────────────────────

#[test]
fn identify_is_answered_by_the_pushed_routing_params_and_set_capabilities_by_the_first_channel() {
    let mut h = Harness::new();
    let routing = h
        .matcher
        .request(Request::Identify {
            ticket: "ticket".into(),
        })
        .unwrap();
    assert_eq!(*h.sent(), [json!({ "Identify": { "ticket": "ticket" } })]);
    assert!(h.reply(json!({ "RoutingParams": { "router_capabilities": { "codecs": [] } } })));
    assert_eq!(
        h.answer(routing),
        json!({ "router_capabilities": { "codecs": [] } })
    );

    let ready = h
        .matcher
        .request(Request::SetCapabilities {
            capabilities: json!({}),
            e2ee_formats: vec![1],
        })
        .unwrap();
    assert!(!h.matcher.is_ready());
    // The snapshot is still the caller's to apply, and the session is ready before it does.
    assert!(!h.reply(json!({ "Channel": {
        "channel_id": "1", "codecs": codecs(), "clients": [], "sources": [], "speakers": []
    } })));
    assert!(h.matcher.is_ready());
    assert_eq!(
        h.answer(ready),
        json!({ "channel_id": "1", "clients": [], "speakers": [], "sources": 0 })
    );
    assert_eq!(h.matcher.len(), 0);
}

#[test]
fn answers_settle_the_request_they_name_and_new_ids_come_from_one_counter() {
    let mut h = Harness::new();
    let source = h.create(create_source(SEND, SourceType::Microphone, None));
    let sink = h.create(create_sink(RECEIVE, remote(3)));
    let connected = h.matcher.request(connect(RECEIVE, json!({}))).unwrap();
    let configured = h
        .matcher
        .request_synced(configure_sink(2, paused(false)))
        .unwrap();
    // Sources, sinks and Sync callbacks share the counter.
    let sent = h.sent().clone();
    assert_eq!(sent[0]["CreateSource"]["new_node"], 1);
    assert_eq!(sent[1]["CreateSink"]["new_node"], 2);
    assert_eq!(
        sent[3..],
        [
            json!({ "ConfigureSink": { "node": 2, "paused": false } }),
            json!({ "Sync": { "callback": 3 } })
        ]
    );
    assert_eq!(h.matcher.len(), 4);

    // Paired by what they name, not by position.
    assert!(h.reply(json!({ "Sink": { "node": 2, "rtp_parameters": {} } })));
    assert_eq!(h.answer(sink), json!({ "node": 2, "rtp_parameters": {} }));
    assert!(h.reply(json!({ "TransportConnected": { "transport": 91 } })));
    assert!(h.reply(json!({ "Source": { "node": 1, "kind": { "type": "Microphone" } } })));
    assert!(h.reply(json!({ "Done": { "callback": 3 } })));
    assert_eq!(h.answer(connected), json!({ "transport": 91 }));
    assert_eq!(
        h.answer(source),
        json!({ "node": 1, "kind": { "type": "Microphone" } })
    );
    h.done(configured);
    assert_eq!(h.matcher.len(), 0);
}

#[test]
fn events_are_handed_on_and_settle_nothing() {
    let mut h = Harness::new();
    let sink = h.create(create_sink(RECEIVE, remote(3)));
    let stream = |node: NodeId, paused: bool| {
        json!({
            "node": node, "owner": "2",
            "kind": { "type": "Stream", "attr": { "codec": "Vp9", "stream_key": "k" } },
            "paused": paused
        })
    };
    for event in [
        json!({ "Channel": { "channel_id": "1", "codecs": codecs(), "clients": [], "sources": [], "speakers": [] } }),
        json!({ "ClientsJoined": { "clients": ["2"] } }),
        json!({ "ClientsLeft": { "clients": ["2"] } }),
        json!({ "SourcesAdded": { "sources": [] } }),
        json!({ "SourcesRemoved": { "nodes": [remote(3)] } }),
        json!({ "SourceReplaced": { "old": remote(3), "new": stream(remote(8), false) } }),
        json!({ "SourceUpdated": { "source": stream(remote(8), true) } }),
        json!({ "Codecs": { "codecs": codecs() } }),
        json!({ "Speakers": { "speakers": [] } }),
        json!({ "SinkLayers": { "node": 1, "layers": { "spatial": 0, "temporal": 1 } } }),
        json!({ "SinkLayers": { "node": 1, "layers": null } }),
        json!({ "Closed": { "nodes": [1] } }),
    ] {
        assert!(!h.reply(event.clone()), "{event}");
    }
    assert_eq!(h.matcher.len(), 1);
    h.reply(json!({ "Sink": { "node": 1, "rtp_parameters": {} } }));
    assert_eq!(h.answer(sink), json!({ "node": 1, "rtp_parameters": {} }));
}

#[test]
fn close_is_sent_and_forgotten_and_every_closed_is_an_event() {
    let mut h = Harness::new();
    // It's answered only while its node is alive, so nothing may wait for that answer.
    assert_eq!(
        h.matcher.request(Request::Close { node: LocalId(4) }),
        Err(MatcherError::NoSuccessAnswer("Close"))
    );
    h.matcher
        .notify(Request::Close { node: LocalId(4) })
        .unwrap();
    assert_eq!(*h.sent(), [json!({ "Close": { "node": 4 } })]);
    assert_eq!(h.matcher.len(), 0);

    // Its answer, or the server closing nodes on its own: both are events.
    assert!(!h.reply(json!({ "Closed": { "nodes": [4] } })));
    assert!(!h.reply(json!({ "Closed": { "nodes": [4, 5] } })));
    assert!(h.protocol_errors.is_empty());

    // A request that gets an answer can't be sent and forgotten.
    let sink = create_sink(RECEIVE, remote(3)).into_request(LocalId(6));
    assert_eq!(
        h.matcher.notify(sink),
        Err(MatcherError::HasAnswer("CreateSink"))
    );
}

#[test]
fn a_message_that_names_a_new_id_takes_it_from_the_counter() {
    let mut h = Harness::new();
    assert_eq!(
        h.matcher.request(Request::Sync {
            callback: LocalId(9)
        }),
        Err(MatcherError::NamesNewId("Sync"))
    );
    let sink = create_sink(RECEIVE, remote(3)).into_request(LocalId(6));
    assert_eq!(
        h.matcher.request(sink),
        Err(MatcherError::NamesNewId("CreateSink"))
    );
    let sync = h.matcher.sync().unwrap();
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 1 } })]);
    h.reply(json!({ "Done": { "callback": 1 } }));
    assert_eq!(h.answer(sync), json!({ "callback": 1 }));
    assert_eq!(h.matcher.last_id(), LocalId(1));
}

#[test]
fn an_error_rejects_the_request_whose_object_it_names_and_is_not_fatal() {
    let mut h = Harness::new();
    let first = h.create(create_sink(RECEIVE, remote(3)));
    let second = h.create(create_sink(RECEIVE, remote(4)));
    // A failed create names its new node, not the source it was for.
    assert!(h.reply(json!({ "Error": {
        "object": { "Sink": 2 }, "code": "NotFound", "message": "source not in channel"
    } })));

    let error = h.failure(second);
    assert_eq!(error.request, "CreateSink");
    assert_eq!(error.error.code, ErrorCode::NotFound);
    assert_eq!(error.error.object, ErrorObject::Sink(LocalId(2)));
    assert!(error.source_gone());
    assert!(
        error
            .to_string()
            .contains("Sink(2) NotFound (source not in channel)")
    );

    h.reply(json!({ "Sink": { "node": 1, "rtp_parameters": {} } }));
    assert_eq!(h.answer(first)["node"], 1);
    // An Error nothing waits for (a request sent and forgotten) is the caller's to log.
    assert!(!h.reply(json!({ "Error": {
        "object": { "Sink": 1 }, "code": "Internal", "message": "request keyframe"
    } })));
    assert!(h.protocol_errors.is_empty());
}

fn request_error(object: ErrorObject, code: ErrorCode) -> VoiceRequestError {
    VoiceRequestError {
        request: "CreateSink",
        error: RequestError {
            object,
            code,
            message: String::new(),
        },
    }
}

#[test]
fn source_gone_is_a_not_found_on_a_source_or_sink_never_on_the_session() {
    assert!(!request_error(ErrorObject::Session, ErrorCode::NotFound).source_gone());
    assert!(!request_error(ErrorObject::Sink(LocalId(1)), ErrorCode::Internal).source_gone());
}

#[test]
fn denied_marks_a_request_refused_for_want_of_a_stream_lease() {
    let mut h = Harness::new();
    let source = h.create(create_source(SEND, SourceType::Stream, Some("1:2:abc")));
    let sink = h.create(create_sink(RECEIVE, remote(4)));
    // What the server sends for each (session.rs): both refusals name the new node.
    h.reply(json!({ "Error": {
        "object": { "Source": 1 }, "code": "Denied", "message": "not allowed to publish this source"
    } }));
    h.reply(json!({ "Error": {
        "object": { "Sink": 2 }, "code": "Denied", "message": "not allowed to receive this source"
    } }));

    let source_error = h.failure(source);
    assert_eq!(source_error.error.code, ErrorCode::Denied);
    assert!(source_error.denied());
    assert!(source_error.to_string().contains("Source(1) Denied"));
    let sink_error = h.failure(sink);
    assert!(sink_error.denied());
    // Denied isn't "the source is gone": the source is still there.
    assert!(!sink_error.source_gone());
    assert!(!request_error(ErrorObject::Session, ErrorCode::NotFound).denied());
}

#[test]
fn a_request_without_a_success_answer_settles_on_the_sync_behind_it() {
    let mut h = Harness::new();
    let sink = h.create(create_sink(RECEIVE, remote(3)));
    let stream = h.create(create_source(SEND, SourceType::Stream, Some("k")));
    let mic = h.create(create_source(SEND, SourceType::Microphone, None));
    h.reply(json!({ "Sink": { "node": 1, "rtp_parameters": {} } }));
    h.reply(json!({ "Source": { "node": 2, "kind": { "type": "Stream", "attr": { "codec": "Vp9", "stream_key": "k" } } } }));
    h.reply(json!({ "Source": { "node": 3, "kind": { "type": "Microphone" } } }));
    for ticket in [sink, stream, mic] {
        h.answer(ticket);
    }
    h.clear_sent();

    let configured = h
        .matcher
        .request_synced(configure_sink(1, paused(true)))
        .unwrap();
    let source_paused = h
        .matcher
        .request_synced(Request::SetSourcePaused {
            node: LocalId(2),
            paused: true,
        })
        .unwrap();
    let mic_paused = h
        .matcher
        .request_synced(Request::SetSourcePaused {
            node: LocalId(3),
            paused: true,
        })
        .unwrap();
    assert_eq!(
        *h.sent(),
        [
            json!({ "ConfigureSink": { "node": 1, "paused": true } }),
            json!({ "Sync": { "callback": 4 } }),
            json!({ "SetSourcePaused": { "node": 2, "paused": true } }),
            json!({ "Sync": { "callback": 5 } }),
            json!({ "SetSourcePaused": { "node": 3, "paused": true } }),
            json!({ "Sync": { "callback": 6 } }),
        ]
    );
    assert!(h.reply(json!({ "Done": { "callback": 4 } })));
    assert!(h.reply(json!({ "Done": { "callback": 5 } })));
    // A microphone is muted through voice state, never SetSourcePaused.
    assert!(h.reply(json!({ "Error": {
        "object": { "Source": 3 }, "code": "NotSupported",
        "message": "microphones are muted through voice state"
    } })));
    // The failed request's Done still comes, and is no surprise.
    assert!(h.reply(json!({ "Done": { "callback": 6 } })));
    h.done(configured);
    h.done(source_paused);
    assert_eq!(h.failure(mic_paused).error.code, ErrorCode::NotSupported);
    assert_eq!(h.matcher.len(), 0);
    assert!(h.protocol_errors.is_empty());
}

#[test]
fn the_removed_requests_and_replies_are_gone() {
    let mut h = Harness::new();
    // No success answer to wait for: ConfigureSink takes request_synced or notify.
    assert_eq!(
        h.matcher.request(configure_sink(1, paused(false))),
        Err(MatcherError::NoSuccessAnswer("ConfigureSink"))
    );
    // An unknown frame is left to the caller, not paired with anything.
    for removed in [
        json!("SessionReady"),
        json!("GroupReceived"),
        json!({ "SinkConfigured": { "node": 1 } }),
        json!({ "SourcePaused": { "node": 1, "paused": true } }),
        json!({ "KeyFrameRequested": { "node": 1 } }),
    ] {
        assert!(!h.reply(removed));
    }
    assert!(h.protocol_errors.is_empty());
}

#[test]
fn an_answer_nothing_is_waiting_for_is_a_protocol_error() {
    let mut h = Harness::new();
    let sink = h.create(create_sink(RECEIVE, remote(3)));
    // A Source for the node a CreateSink named, and a Done nobody asked for.
    assert!(h.reply(json!({ "Source": { "node": 1, "kind": { "type": "Microphone" } } })));
    assert!(h.reply(json!({ "Done": { "callback": 9 } })));
    assert_eq!(h.protocol_errors.len(), 2);
    // The request is still waiting for its own answer.
    assert_eq!(h.matcher.len(), 1);
    h.reply(json!({ "Sink": { "node": 1, "rtp_parameters": {} } }));
    assert_eq!(h.answer(sink)["node"], 1);
}

#[test]
fn only_the_oldest_waiting_request_has_a_running_timeout() {
    let mut h = Harness::with_timeout(Duration::from_millis(100));
    let start = h.advance(Duration::ZERO);
    h.create(create_sink(RECEIVE, remote(3)));
    h.create(create_sink(RECEIVE, remote(4)));
    assert_eq!(
        h.matcher.deadline(),
        Some(start + Duration::from_millis(100))
    );

    let answered = h.advance(Duration::from_millis(60));
    h.reply(json!({ "Sink": { "node": 1, "rtp_parameters": {} } }));
    // The first timer went with its request and the second request got a fresh one.
    assert_eq!(
        h.matcher.deadline(),
        Some(answered + Duration::from_millis(100))
    );
    assert_eq!(
        h.matcher.poll_timeout(start + Duration::from_millis(100)),
        None
    );
    let late = h.advance(Duration::from_millis(100));
    assert_eq!(h.matcher.poll_timeout(late), Some("CreateSink"));
    // Each arming fires once.
    assert_eq!(h.matcher.poll_timeout(late), None);
}

#[test]
fn close_settles_everything_in_flight_and_refuses_new_requests() {
    let mut h = Harness::new();
    let first = h.create(create_sink(RECEIVE, remote(3)));
    let synced = h
        .matcher
        .request_synced(configure_sink(1, paused(false)))
        .unwrap();
    h.matcher.close("socket closed");
    assert_eq!(
        h.outcome(first),
        Some(Outcome::Closed("socket closed".into()))
    );
    assert_eq!(
        h.outcome(synced),
        Some(Outcome::Closed("socket closed".into()))
    );
    assert_eq!(
        h.matcher.create(create_sink(RECEIVE, remote(4))),
        Err(MatcherError::Closed("socket closed".into()))
    );
    assert_eq!(
        h.matcher.notify(Request::Close { node: LocalId(1) }),
        Err(MatcherError::Closed("socket closed".into()))
    );
    assert_eq!(h.sent().len(), 3);
    assert_eq!(h.matcher.deadline(), None);
}

#[test]
fn restart_ice_is_answered_by_ice_restarted_for_its_transport() {
    let mut h = Harness::new();
    let send = h
        .matcher
        .request(Request::RestartIce { transport: SEND })
        .unwrap();
    let receive = h
        .matcher
        .request(Request::RestartIce { transport: RECEIVE })
        .unwrap();
    assert_eq!(
        *h.sent(),
        [
            json!({ "RestartIce": { "transport": 90 } }),
            json!({ "RestartIce": { "transport": 91 } })
        ]
    );
    let ice = json!({ "usernameFragment": "u", "password": "p", "iceLite": true });
    assert!(h.reply(json!({ "IceRestarted": { "transport": 91, "ice_parameters": ice } })));
    assert_eq!(
        h.answer(receive),
        json!({ "transport": 91, "ice_parameters": ice })
    );
    // A failure names the transport.
    assert!(h.reply(
        json!({ "Error": { "object": { "Transport": 90 }, "code": "Internal", "message": "x" } })
    ));
    assert_eq!(h.failure(send).error.code, ErrorCode::Internal);
    assert_eq!(h.matcher.len(), 0);
}

// ─── Resume ──────────────────────────────────────────────────────

#[test]
fn a_detached_matcher_holds_what_is_in_flight_refuses_new_requests_and_times_nothing() {
    let mut h = Harness::new();
    let sink = h.create(create_sink(RECEIVE, remote(3)));
    assert!(h.matcher.deadline().is_some());
    h.matcher.detach("socket gone");
    assert!(h.matcher.is_detached());
    assert_eq!(h.matcher.len(), 1);
    assert_eq!(h.matcher.deadline(), None);
    let gone = Err(MatcherError::Detached("socket gone".into()));
    assert_eq!(h.matcher.sync(), gone);
    assert_eq!(
        h.matcher
            .create(create_sink(RECEIVE, remote(4)))
            .map(|_| ()),
        Err(MatcherError::Detached("socket gone".into()))
    );
    assert_eq!(
        h.matcher
            .request_synced(configure_sink(1, SinkConfig::default())),
        gone
    );
    assert_eq!(
        h.matcher.notify(Request::Close { node: LocalId(1) }),
        Err(MatcherError::Detached("socket gone".into()))
    );
    assert_eq!(h.sent().len(), 1);
    // Closing for good still settles what was held.
    h.matcher.close("over");
    assert_eq!(h.outcome(sink), Some(Outcome::Closed("over".into())));
    assert!(!h.matcher.is_detached());
}

#[test]
fn after_a_resume_the_replay_answers_what_arrived_and_the_done_behind_it_resends_what_was_lost() {
    let mut h = Harness::new();
    let source = h.create(create_source(SEND, SourceType::Webcam, None)); // 1
    let lost_sink = h.create(create_sink(RECEIVE, remote(3))); // 2
    let synced = h
        .matcher
        .request_synced(configure_sink(9, paused(false)))
        .unwrap(); // Sync 3
    let lost_config = h
        .matcher
        .request_synced(configure_sink(
            9,
            SinkConfig {
                priority: NonZeroU8::new(2),
                ..SinkConfig::default()
            },
        ))
        .unwrap(); // Sync 4
    let connect_send = h.matcher.request(connect(SEND, json!({}))).unwrap();
    let lost_connect = h.matcher.request(connect(RECEIVE, json!({}))).unwrap();
    let lost_restart = h
        .matcher
        .request(Request::RestartIce { transport: SEND })
        .unwrap();
    let lost_group = h
        .matcher
        .request_synced(Request::Group(GroupRequest::Ready { epoch: 2 }))
        .unwrap(); // Sync 5
    h.matcher.detach("socket gone");
    h.clear_sent();

    // Resumed: new requests are accepted again, and only a Sync goes out, behind the replay.
    let resumed = h.matcher.resume().unwrap();
    assert!(!h.matcher.is_detached());
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 6 } })]);
    assert!(h.matcher.deadline().is_some());

    // The replay answers whatever reached the server, like any answer.
    let webcam = json!({ "type": "Webcam", "attr": { "codec": "Vp9" } });
    assert!(h.reply(json!({ "Source": { "node": 1, "kind": webcam } })));
    assert!(h.reply(json!({ "Done": { "callback": 3 } })));
    assert!(h.reply(json!({ "TransportConnected": { "transport": 90 } })));
    assert_eq!(h.answer(source), json!({ "node": 1, "kind": webcam }));
    h.done(synced);
    assert_eq!(h.answer(connect_send), json!({ "transport": 90 }));

    // A request made before the Done goes out after the Sync, so it is never in doubt.
    let fresh = h.create(create_sink(RECEIVE, remote(7))); // 7
    h.clear_sent();

    // The Done: everything sent before the drop and still waiting was lost. Creates and Syncs
    // get new ids (the old ones are below ids the server has seen); the rest goes out as it
    // was, in order.
    assert!(h.reply(json!({ "Done": { "callback": 6 } })));
    h.done(resumed);
    assert_eq!(
        *h.sent(),
        [
            json!({ "CreateSink": { "new_node": 8, "transport": 91, "source": remote(3) } }),
            json!({ "ConfigureSink": { "node": 9, "priority": 2 } }),
            json!({ "Sync": { "callback": 9 } }),
            json!({ "ConnectTransport": { "transport": 91, "transport_parameters": { "dtlsParameters": {} } } }),
            json!({ "RestartIce": { "transport": 90 } }),
            json!({ "Group": { "Ready": { "epoch": 2 } } }),
            json!({ "Sync": { "callback": 10 } }),
        ]
    );
    assert_eq!(h.matcher.len(), 6);

    // And they are answered like any request; a create settles with its new node.
    h.reply(json!({ "Sink": { "node": 7, "rtp_parameters": {} } }));
    h.reply(json!({ "Sink": { "node": 8, "rtp_parameters": { "codecs": ["x"] } } }));
    h.reply(json!({ "Done": { "callback": 9 } }));
    h.reply(json!({ "TransportConnected": { "transport": 91 } }));
    h.reply(json!({ "IceRestarted": { "transport": 90, "ice_parameters": {} } }));
    h.reply(json!({ "Done": { "callback": 10 } }));
    assert_eq!(h.answer(fresh), json!({ "node": 7, "rtp_parameters": {} }));
    assert_eq!(
        h.answer(lost_sink),
        json!({ "node": 8, "rtp_parameters": { "codecs": ["x"] } })
    );
    h.done(lost_config);
    assert_eq!(h.answer(lost_connect), json!({ "transport": 91 }));
    assert_eq!(
        h.answer(lost_restart),
        json!({ "transport": 90, "ice_parameters": {} })
    );
    h.done(lost_group);
    assert_eq!(h.matcher.len(), 0);
    assert!(h.protocol_errors.is_empty());

    // New ids continue above everything this session used.
    let (_, id) = h.matcher.create(create_sink(RECEIVE, remote(6))).unwrap();
    assert_eq!(id, LocalId(11));
    assert_eq!(h.sent().last().unwrap()["CreateSink"]["new_node"], 11);
}

#[test]
fn a_replayed_error_settles_a_request_in_doubt_and_only_its_sync_can_still_be_lost() {
    let mut h = Harness::new();
    let sink = h.create(create_sink(RECEIVE, remote(3))); // 1
    let source_paused = h
        .matcher
        .request_synced(Request::SetSourcePaused {
            node: LocalId(4),
            paused: true,
        })
        .unwrap(); // Sync 2
    h.matcher.detach("socket gone");
    h.clear_sent();
    let resumed = h.matcher.resume().unwrap(); // Sync 3
    h.reply(
        json!({ "Error": { "object": { "Sink": 1 }, "code": "NotFound", "message": "no source" } }),
    );
    // SetSourcePaused failed and its Sync never made it: nothing is left to send.
    h.reply(
        json!({ "Error": { "object": { "Source": 4 }, "code": "NotSupported", "message": "x" } }),
    );
    h.reply(json!({ "Done": { "callback": 3 } }));
    h.done(resumed);
    assert!(h.failure(sink).source_gone());
    assert_eq!(h.failure(source_paused).error.code, ErrorCode::NotSupported);
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 3 } })]);
    assert_eq!(h.matcher.len(), 0);
}

#[test]
fn a_drop_before_the_done_leaves_everything_for_the_next_resume_whose_sync_takes_over() {
    let mut h = Harness::new();
    let lost = h.create(create_sink(RECEIVE, remote(3))); // 1
    h.matcher.detach("socket gone");
    let first = h.matcher.resume().unwrap(); // Sync 2
    h.matcher.detach("socket gone again");
    assert_eq!(h.matcher.len(), 2);
    h.clear_sent();

    let second = h.matcher.resume().unwrap(); // Sync 3
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 3 } })]);
    // The first Sync did reach the server, so its Done comes in the replay. It sorts nothing
    // out: requests on the second socket aren't covered by it.
    h.reply(json!({ "Done": { "callback": 2 } }));
    h.done(first);
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 3 } })]);
    h.reply(json!({ "Done": { "callback": 3 } }));
    h.done(second);
    assert_eq!(
        *h.sent().last().unwrap(),
        json!({ "CreateSink": { "new_node": 4, "transport": 91, "source": remote(3) } })
    );
    h.reply(json!({ "Sink": { "node": 4, "rtp_parameters": {} } }));
    assert_eq!(h.answer(lost)["node"], 4);
    assert!(h.protocol_errors.is_empty());

    // When the earlier Sync was lost too, the later Done settles it, and it isn't resent.
    h.matcher.detach("socket gone");
    let lost_sync = h.matcher.resume().unwrap(); // Sync 5
    h.matcher.detach("socket gone again");
    h.clear_sent();
    let third = h.matcher.resume().unwrap(); // Sync 6
    h.reply(json!({ "Done": { "callback": 6 } }));
    h.done(third);
    assert_eq!(h.outcome(lost_sync), Some(Outcome::Superseded));
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 6 } })]);
    assert_eq!(h.matcher.len(), 0);
}

#[test]
fn a_notified_request_lost_with_the_socket_goes_out_again_unless_an_answer_vouched_for_it() {
    let mut h = Harness::new();
    h.matcher
        .notify(Request::Close { node: LocalId(4) })
        .unwrap();
    let confirmed = h
        .matcher
        .request_synced(configure_sink(5, SinkConfig::default()))
        .unwrap(); // Sync 1
    // The Sync went out after Close 4, so Close 4 arrived.
    h.reply(json!({ "Done": { "callback": 1 } }));
    h.done(confirmed);
    h.matcher
        .notify(Request::Close { node: LocalId(6) })
        .unwrap();
    h.matcher
        .notify(Request::RequestKeyFrame { node: LocalId(7) })
        .unwrap();
    h.matcher.detach("socket gone");
    h.clear_sent();

    // The resume's own Sync went out on the new socket: its Done vouches for nothing sent on
    // the old one.
    let resumed = h.matcher.resume().unwrap(); // Sync 2
    h.reply(json!({ "Done": { "callback": 2 } }));
    h.done(resumed);
    assert_eq!(
        *h.sent(),
        [
            json!({ "Sync": { "callback": 2 } }),
            json!({ "Close": { "node": 6 } }),
            json!({ "RequestKeyFrame": { "node": 7 } }),
        ]
    );

    // A replayed Done of a Sync sent after them on the old socket does.
    let later = h
        .matcher
        .request_synced(configure_sink(5, SinkConfig::default()))
        .unwrap(); // Sync 3
    h.matcher.detach("socket gone");
    h.clear_sent();
    let again = h.matcher.resume().unwrap(); // Sync 4
    h.reply(json!({ "Done": { "callback": 3 } }));
    h.reply(json!({ "Done": { "callback": 4 } }));
    h.done(again);
    h.done(later);
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 4 } })]);
}

#[test]
fn a_resume_can_only_lose_what_a_ready_session_can_resend() {
    let mut h = Harness::new();
    let capabilities = h
        .matcher
        .request(Request::SetCapabilities {
            capabilities: json!({}),
            e2ee_formats: vec![1],
        })
        .unwrap();
    h.matcher.detach("socket gone");
    let resumed = h.matcher.resume().unwrap(); // Sync 1
    h.reply(json!({ "Done": { "callback": 1 } }));
    h.done(resumed);
    assert!(matches!(
        h.outcome(capabilities),
        Some(Outcome::Lost(VoiceProtocolError(_)))
    ));
    h.matcher.close("over");
    assert_eq!(h.matcher.resume(), Err(MatcherError::Closed("over".into())));
}

// ─── E2EE group ──────────────────────────────────────────────────

#[test]
fn group_requests_settle_on_a_sync_group_events_are_events_and_update_required_is_told_apart() {
    let mut h = Harness::new();
    let key_package = h
        .matcher
        .request_synced(Request::Group(GroupRequest::KeyPackage {
            key_package: "AQID".into(),
        }))
        .unwrap();
    assert_eq!(
        *h.sent(),
        [
            json!({ "Group": { "KeyPackage": { "key_package": "AQID" } } }),
            json!({ "Sync": { "callback": 1 } }),
        ]
    );
    assert!(h.reply(json!({ "Done": { "callback": 1 } })));
    h.done(key_package);

    // Group events are handed on and settle nothing.
    assert!(!h.reply(json!({ "Group": { "Execute": { "epoch": 2 } } })));
    assert!(!h.reply(json!({ "Group": "Rejoin" })));

    let capabilities = h
        .matcher
        .request(Request::SetCapabilities {
            capabilities: json!({}),
            e2ee_formats: vec![1],
        })
        .unwrap();
    h.reply(
        json!({ "Error": { "object": "Session", "code": "UpdateRequired", "message": "update" } }),
    );
    assert!(h.failure(capabilities).update_required());
}

#[test]
fn snapshots_keep_the_group_params() {
    let mut state = VoiceChannelState::new();
    let group = json!({ "ciphersuite": 1, "external_sender": "AA==", "format": 1 });
    state.apply_snapshot(&snapshot(json!({ "channel_id": "1", "group": group })));
    assert_eq!(
        serde_json::to_value(state.group.as_ref().unwrap()).unwrap(),
        group
    );
    state.reset();
    assert_eq!(state.group, None);
}

// ─── Transports ──────────────────────────────────────────────────

#[test]
fn create_transport_takes_its_id_from_the_counter_sources_sinks_and_syncs_share() {
    let mut h = Harness::new();
    let synced = h
        .matcher
        .request_synced(configure_sink(7, paused(false)))
        .unwrap();
    let created = h.create(Create::Transport {
        direction: Direction::Send,
    });
    let source = h.create(create_source(LocalId(2), SourceType::Microphone, None));
    assert_eq!(
        *h.sent(),
        [
            json!({ "ConfigureSink": { "node": 7, "paused": false } }),
            json!({ "Sync": { "callback": 1 } }),
            json!({ "CreateTransport": { "new_transport": 2, "direction": "Send" } }),
            json!({ "CreateSource": {
                "new_node": 3, "transport": 2, "kind": "Microphone",
                "rtp_parameters": {}, "replaces": null, "stream_key": null
            } }),
        ]
    );

    h.reply(json!({ "Done": { "callback": 1 } }));
    let parameters = json!({
        "id": "t1",
        "ice_parameters": { "usernameFragment": "u", "password": "p", "iceLite": true },
        "ice_candidates": [{ "protocol": "udp", "ip": "1.2.3.4", "port": 4000 }],
        "dtls_parameters": { "role": "auto", "fingerprints": [] }
    });
    assert!(h.reply(json!({ "Transport": { "transport": 2, "parameters": parameters } })));
    // The node's parameters come back untouched, to be read as TransportParameters.
    let answer = h.answer(created);
    assert_eq!(answer, json!({ "transport": 2, "parameters": parameters }));
    let read = TransportParameters::from_value(&answer["parameters"]).unwrap();
    assert_eq!(read.id, "t1");
    assert_eq!(read.ice_parameters, parameters["ice_parameters"]);
    h.reply(json!({ "Source": { "node": 3, "kind": { "type": "Microphone" } } }));
    assert_eq!(h.answer(source)["node"], 3);
    h.done(synced);
    assert_eq!(h.matcher.len(), 0);
    assert!(h.protocol_errors.is_empty());
}

#[test]
fn transport_answers_are_keyed_by_the_transport_they_name() {
    let mut h = Harness::new();
    let created = h.create(Create::Transport {
        direction: Direction::Receive,
    }); // 1
    let connected = h.matcher.request(connect(SEND, json!({}))).unwrap();
    let restarted = h
        .matcher
        .request(Request::RestartIce { transport: SEND })
        .unwrap();
    let closed = h
        .matcher
        .request(Request::CloseTransport { transport: SEND })
        .unwrap();
    // Answers for another transport settle none of them, and nothing waits for them.
    for other in [
        json!({ "Transport": { "transport": 2, "parameters": {} } }),
        json!({ "Transport": { "transport": 90, "parameters": {} } }),
        json!({ "TransportConnected": { "transport": 1 } }),
        json!({ "IceRestarted": { "transport": 91, "ice_parameters": {} } }),
        json!({ "TransportClosed": { "transport": 91 } }),
    ] {
        assert!(h.reply(other));
    }
    assert_eq!(h.protocol_errors.len(), 5);
    assert_eq!(h.matcher.len(), 4);

    h.reply(json!({ "Transport": { "transport": 1, "parameters": { "id": "t" } } }));
    h.reply(json!({ "TransportConnected": { "transport": 90 } }));
    h.reply(json!({ "IceRestarted": { "transport": 90, "ice_parameters": { "usernameFragment": "u" } } }));
    h.reply(json!({ "TransportClosed": { "transport": 90 } }));
    assert_eq!(h.answer(created)["parameters"]["id"], "t");
    assert_eq!(h.answer(connected), json!({ "transport": 90 }));
    assert_eq!(
        h.answer(restarted)["ice_parameters"],
        json!({ "usernameFragment": "u" })
    );
    assert_eq!(h.answer(closed), json!({ "transport": 90 }));
    assert_eq!(h.matcher.len(), 0);
    assert_eq!(h.protocol_errors.len(), 5);
}

#[test]
fn an_error_on_a_transport_rejects_the_request_about_that_transport_and_no_other() {
    let mut h = Harness::new();
    let first = h.matcher.request(connect(SEND, json!({}))).unwrap();
    let second = h.matcher.request(connect(RECEIVE, json!({}))).unwrap();
    assert!(h.reply(
        json!({ "Error": { "object": { "Transport": 91 }, "code": "Internal", "message": "dtls" } })
    ));
    let error = h.failure(second);
    assert_eq!(error.request, "ConnectTransport");
    assert_eq!(error.error.object, ErrorObject::Transport(RECEIVE));
    assert!(error.to_string().contains("Transport(91) Internal"));
    assert_eq!(h.matcher.len(), 1);
    h.reply(json!({ "TransportConnected": { "transport": 90 } }));
    assert_eq!(h.answer(first), json!({ "transport": 90 }));

    // A transport past the node's limit of 8 is refused on the id its create named.
    let past_limit = h.create(Create::Transport {
        direction: Direction::Send,
    }); // 1
    let closing = h
        .matcher
        .request(Request::CloseTransport { transport: SEND })
        .unwrap();
    assert!(h.reply(json!({ "Error": {
        "object": { "Transport": 1 }, "code": "InvalidState", "message": "at most 8 transports"
    } })));
    let refused = h.failure(past_limit);
    assert_eq!(refused.request, "CreateTransport");
    assert_eq!(refused.error.code, ErrorCode::InvalidState);
    assert_eq!(refused.error.object, ErrorObject::Transport(LocalId(1)));
    // One about a transport no request waits on is no one's.
    assert!(!h.reply(
        json!({ "Error": { "object": { "Transport": 1 }, "code": "NotFound", "message": "x" } })
    ));
    assert_eq!(h.matcher.len(), 1);
    h.reply(json!({ "TransportClosed": { "transport": 90 } }));
    assert_eq!(h.answer(closing), json!({ "transport": 90 }));
    assert!(h.protocol_errors.is_empty());
}

#[test]
fn an_error_on_the_session_is_not_claimed_by_transport_requests() {
    let mut h = Harness::new();
    let created = h.create(Create::Transport {
        direction: Direction::Send,
    }); // 1
    let connected = h.matcher.request(connect(SEND, json!({}))).unwrap();
    let restarted = h
        .matcher
        .request(Request::RestartIce { transport: SEND })
        .unwrap();
    let closed = h
        .matcher
        .request(Request::CloseTransport { transport: RECEIVE })
        .unwrap();
    let group = h
        .matcher
        .request_synced(Request::Group(GroupRequest::Ready { epoch: 2 }))
        .unwrap(); // Sync 2
    // The group request's error goes to it, not to the older transport requests.
    assert!(h.reply(json!({ "Error": { "object": "Session", "code": "InvalidState", "message": "not in a group" } })));
    // Its Sync settles it as failed.
    h.reply(json!({ "Done": { "callback": 2 } }));
    assert_eq!(h.failure(group).request, "Group");
    // With nothing else waiting on the session, its error is no one's.
    assert!(!h.reply(json!({ "Error": { "object": "Session", "code": "InvalidState", "message": "session not ready" } })));
    assert_eq!(h.matcher.len(), 4);
    h.reply(json!({ "Transport": { "transport": 1, "parameters": { "id": "t" } } }));
    h.reply(json!({ "TransportConnected": { "transport": 90 } }));
    h.reply(json!({ "IceRestarted": { "transport": 90, "ice_parameters": {} } }));
    h.reply(json!({ "TransportClosed": { "transport": 91 } }));
    assert_eq!(h.answer(created)["parameters"]["id"], "t");
    assert_eq!(h.answer(connected), json!({ "transport": 90 }));
    assert_eq!(
        h.answer(restarted),
        json!({ "transport": 90, "ice_parameters": {} })
    );
    assert_eq!(h.answer(closed), json!({ "transport": 91 }));
}

#[test]
fn close_transport_hands_on_the_closed_for_what_was_on_it_and_settles_on_transport_closed() {
    let mut h = Harness::new();
    let closed = h
        .matcher
        .request(Request::CloseTransport { transport: SEND })
        .unwrap();
    assert_eq!(
        *h.sent(),
        [json!({ "CloseTransport": { "transport": 90 } })]
    );
    // The sources and sinks on it close first, as an event.
    assert!(!h.reply(json!({ "Closed": { "nodes": [4, 5] } })));
    assert_eq!(h.matcher.len(), 1);
    assert!(h.reply(json!({ "TransportClosed": { "transport": 90 } })));
    assert_eq!(h.answer(closed), json!({ "transport": 90 }));

    // With nothing on it, TransportClosed comes alone.
    let empty = h
        .matcher
        .request(Request::CloseTransport { transport: RECEIVE })
        .unwrap();
    assert!(h.reply(json!({ "TransportClosed": { "transport": 91 } })));
    assert_eq!(h.answer(empty), json!({ "transport": 91 }));
    assert_eq!(h.matcher.len(), 0);
    assert!(h.protocol_errors.is_empty());
}

#[test]
fn after_a_resume_a_lost_create_transport_gets_a_new_id_and_a_lost_close_transport_goes_out_as_it_was()
 {
    let mut h = Harness::new();
    let arrived = h.create(Create::Transport {
        direction: Direction::Send,
    }); // 1
    let lost_create = h.create(Create::Transport {
        direction: Direction::Send,
    }); // 2
    let arrived_close = h
        .matcher
        .request(Request::CloseTransport { transport: SEND })
        .unwrap();
    let lost_close = h
        .matcher
        .request(Request::CloseTransport { transport: RECEIVE })
        .unwrap();
    h.matcher.detach("socket gone");
    h.clear_sent();

    let resumed = h.matcher.resume().unwrap(); // Sync 3
    assert_eq!(*h.sent(), [json!({ "Sync": { "callback": 3 } })]);
    // The replay answers what reached the node.
    assert!(h.reply(json!({ "Transport": { "transport": 1, "parameters": { "id": "a" } } })));
    assert!(!h.reply(json!({ "Closed": { "nodes": [5] } })));
    assert!(h.reply(json!({ "TransportClosed": { "transport": 90 } })));
    assert_eq!(h.answer(arrived)["transport"], 1);
    assert_eq!(h.answer(arrived_close), json!({ "transport": 90 }));
    h.clear_sent();

    // The Done: the create goes out around an id above the resume's Sync, the close as it was.
    h.reply(json!({ "Done": { "callback": 3 } }));
    h.done(resumed);
    assert_eq!(
        *h.sent(),
        [
            json!({ "CreateTransport": { "new_transport": 4, "direction": "Send" } }),
            json!({ "CloseTransport": { "transport": 91 } }),
        ]
    );
    h.reply(json!({ "Transport": { "transport": 4, "parameters": { "id": "b" } } }));
    h.reply(json!({ "TransportClosed": { "transport": 91 } }));
    // The caller takes the transport's id from the answer.
    assert_eq!(
        h.answer(lost_create),
        json!({ "transport": 4, "parameters": { "id": "b" } })
    );
    assert_eq!(h.answer(lost_close), json!({ "transport": 91 }));
    assert_eq!(h.matcher.len(), 0);
    assert!(h.protocol_errors.is_empty());
}

#[test]
fn a_transport_answer_vouches_for_what_was_notified_before_its_create_transport() {
    let mut h = Harness::new();
    h.matcher
        .notify(Request::Close { node: LocalId(4) })
        .unwrap();
    let created = h.create(Create::Transport {
        direction: Direction::Send,
    }); // 1
    // The node answered the CreateTransport, so it got the Close sent before it.
    h.reply(json!({ "Transport": { "transport": 1, "parameters": {} } }));
    h.answer(created);
    h.matcher
        .notify(Request::Close { node: LocalId(6) })
        .unwrap();
    h.matcher.detach("socket gone");
    h.clear_sent();

    let resumed = h.matcher.resume().unwrap(); // Sync 2
    h.reply(json!({ "Done": { "callback": 2 } }));
    h.done(resumed);
    assert_eq!(
        *h.sent(),
        [
            json!({ "Sync": { "callback": 2 } }),
            json!({ "Close": { "node": 6 } })
        ]
    );
}

#[test]
fn transport_parameters_read_the_snake_case_keys_and_keep_the_values() {
    let ice = json!({ "usernameFragment": "u", "password": "p" });
    let read = TransportParameters::from_value(&json!({
        "id": "t1",
        "ice_parameters": ice,
        "ice_candidates": [{ "foundation": "f" }],
        "dtls_parameters": { "role": "auto", "fingerprints": [] }
    }))
    .unwrap();
    assert_eq!(read.id, "t1");
    assert_eq!(read.ice_parameters, ice);
    assert_eq!(read.ice_candidates, [json!({ "foundation": "f" })]);
    assert_eq!(
        read.dtls_parameters,
        json!({ "role": "auto", "fingerprints": [] })
    );
}

// ─── Channel state ───────────────────────────────────────────────

fn nodes(sources: &[pylon_voice_signal::Source]) -> Vec<NodeId> {
    sources.iter().map(|source| source.node.clone()).collect()
}

fn flat(
    node: NodeId,
    owner: &str,
    kind: SourceType,
    codec: Option<VideoCodec>,
    stream_key: Option<&str>,
    paused: bool,
) -> pylon_voice_signal::Source {
    pylon_voice_signal::Source {
        node,
        owner: snowflake(owner),
        kind,
        codec,
        stream_key: stream_key.map(key),
        paused,
    }
}

#[test]
fn a_snapshot_replaces_channel_state_and_reports_the_source_diff() {
    let mut state = VoiceChannelState::new();
    let diff = state.apply_snapshot(&snapshot(json!({
        "channel_id": "100",
        "codecs": codecs(),
        "clients": ["1", "2"],
        "sources": [
            { "node": remote(3), "owner": "1", "kind": { "type": "Microphone" }, "paused": false },
            { "node": remote(4), "owner": "2", "kind": { "type": "Microphone" }, "paused": false }
        ],
        "speakers": ["1"]
    })));
    assert_eq!(state.channel_id, Some(snowflake("100")));
    assert_eq!(
        serde_json::to_value(state.codecs.as_ref().unwrap()).unwrap(),
        codecs()
    );
    assert_eq!(state.clients, snowflakes(&["1", "2"]));
    assert_eq!(nodes(&diff.added), [remote(3), remote(4)]);
    assert!(diff.removed.is_empty());
    assert_eq!(diff.speakers.started, snowflakes(&["1"]));
    assert!(diff.speakers.stopped.is_empty());

    // A resync repeating node 4 must not report it as new.
    let diff = state.apply_snapshot(&snapshot(json!({
        "channel_id": "100",
        "codecs": { "allowed": ["Vp9", "H264"], "preferred": "Vp9" },
        "clients": ["2", "5"],
        "sources": [
            { "node": remote(4), "owner": "2", "kind": { "type": "Microphone" }, "paused": false },
            { "node": remote(9), "owner": "5", "kind": { "type": "Webcam", "attr": { "codec": "Vp9" } }, "paused": false }
        ],
        "speakers": ["5"]
    })));
    assert_eq!(
        serde_json::to_value(state.codecs.as_ref().unwrap()).unwrap(),
        json!({ "allowed": ["Vp9", "H264"], "preferred": "Vp9" })
    );
    assert_eq!(
        diff.added,
        [flat(
            remote(9),
            "5",
            SourceType::Webcam,
            Some(VideoCodec::Vp9),
            None,
            false
        )]
    );
    assert_eq!(nodes(&diff.removed), [remote(3)]);
    assert!(diff.updated.is_empty());
    assert_eq!(diff.speakers.started, snowflakes(&["5"]));
    assert_eq!(diff.speakers.stopped, snowflakes(&["1"]));
    assert_eq!(state.clients, snowflakes(&["2", "5"]));
}

#[test]
fn a_source_kind_flattens_into_its_type_codec_and_stream() {
    let mut state = VoiceChannelState::new();
    state.apply_snapshot(&snapshot(json!({
        "channel_id": "1",
        "codecs": codecs(),
        "clients": ["7"],
        "sources": [
            { "node": remote(3), "owner": "7", "kind": { "type": "Microphone" }, "paused": false },
            { "node": remote(4), "owner": "7", "kind": { "type": "Webcam", "attr": { "codec": "Vp9" } }, "paused": false },
            { "node": remote(5), "owner": "7", "kind": { "type": "Stream", "attr": { "codec": "Av1", "stream_key": "1:7:abc" } }, "paused": true },
            { "node": remote(6), "owner": "7", "kind": { "type": "StreamAudio", "attr": { "stream_key": "1:7:abc" } }, "paused": false }
        ],
        "speakers": []
    })));
    assert_eq!(
        state.source(&remote(3)),
        Some(&flat(
            remote(3),
            "7",
            SourceType::Microphone,
            None,
            None,
            false
        ))
    );
    assert_eq!(
        state.source(&remote(4)),
        Some(&flat(
            remote(4),
            "7",
            SourceType::Webcam,
            Some(VideoCodec::Vp9),
            None,
            false
        ))
    );
    assert_eq!(
        state.source(&remote(5)),
        Some(&flat(
            remote(5),
            "7",
            SourceType::Stream,
            Some(VideoCodec::Av1),
            Some("1:7:abc"),
            true
        ))
    );
    assert_eq!(
        state.source(&remote(6)),
        Some(&flat(
            remote(6),
            "7",
            SourceType::StreamAudio,
            None,
            Some("1:7:abc"),
            false
        ))
    );
    let stream: Vec<NodeId> = state
        .stream_sources(&key("1:7:abc"))
        .into_iter()
        .map(|source| source.node.clone())
        .collect();
    assert_eq!(stream, [remote(5), remote(6)]);
    assert!(state.stream_sources(&key("other")).is_empty());
}

fn wire_stream(paused: bool) -> Value {
    json!({
        "node": remote(4), "owner": "7",
        "kind": { "type": "Stream", "attr": { "codec": "Vp9", "stream_key": "k" } },
        "paused": paused
    })
}

fn flat_stream(paused: bool) -> pylon_voice_signal::Source {
    flat(
        remote(4),
        "7",
        SourceType::Stream,
        Some(VideoCodec::Vp9),
        Some("k"),
        paused,
    )
}

#[test]
fn source_updated_changes_a_known_source_and_reports_only_real_changes() {
    let mut state = VoiceChannelState::new();
    state.apply_snapshot(&snapshot(json!({
        "channel_id": "1", "codecs": codecs(), "clients": ["7"], "sources": [wire_stream(false)]
    })));

    assert_eq!(
        state.update_source(&channel_source(wire_stream(true))),
        Some(flat_stream(true))
    );
    assert!(state.source(&remote(4)).unwrap().paused);
    // Repeating it changes nothing.
    assert_eq!(
        state.update_source(&channel_source(wire_stream(true))),
        None
    );
    // A source we don't know isn't added by an update.
    let mut unknown = wire_stream(true);
    unknown["node"] = json!(remote(99));
    assert_eq!(state.update_source(&channel_source(unknown)), None);
    assert_eq!(state.source(&remote(99)), None);
}

#[test]
fn a_resync_snapshot_reports_sources_whose_pause_changed() {
    let mut state = VoiceChannelState::new();
    state.apply_snapshot(&snapshot(json!({
        "channel_id": "1", "codecs": codecs(), "clients": ["7"], "sources": [wire_stream(false)]
    })));
    let diff = state.apply_snapshot(&snapshot(json!({
        "channel_id": "1", "codecs": codecs(), "clients": ["7"], "sources": [wire_stream(true)]
    })));
    assert!(diff.added.is_empty());
    assert!(diff.removed.is_empty());
    assert_eq!(diff.updated, [flat_stream(true)]);
}

#[test]
fn deltas_are_idempotent_and_report_only_real_changes() {
    let mut state = VoiceChannelState::new();
    state.apply_snapshot(&snapshot(json!({
        "channel_id": "1", "codecs": codecs(), "clients": [], "sources": [], "speakers": []
    })));

    assert_eq!(
        state.add_clients(&snowflakes(&["7", "7"])),
        snowflakes(&["7"])
    );
    assert!(state.add_clients(&snowflakes(&["7"])).is_empty());
    let mic = channel_source(json!({
        "node": remote(11), "owner": "7", "kind": { "type": "Microphone" }, "paused": false
    }));
    assert_eq!(
        state.add_sources(std::slice::from_ref(&mic)),
        [flat(
            remote(11),
            "7",
            SourceType::Microphone,
            None,
            None,
            false
        )]
    );
    assert!(state.add_sources(std::slice::from_ref(&mic)).is_empty());
    assert_eq!(state.source(&remote(11)).unwrap().owner, snowflake("7"));

    assert_eq!(
        nodes(&state.remove_sources(&[remote(11), remote(12)])),
        [remote(11)]
    );
    assert_eq!(state.source(&remote(11)), None);
    assert_eq!(
        state.remove_clients(&snowflakes(&["7", "8"])),
        snowflakes(&["7"])
    );
}

#[test]
fn a_replaced_source_swaps_nodes_and_reports_both_halves() {
    let mut state = VoiceChannelState::new();
    state.apply_snapshot(&snapshot(json!({
        "channel_id": "1",
        "codecs": codecs(),
        "clients": ["7"],
        "sources": [{
            "node": remote(3), "owner": "7",
            "kind": { "type": "Stream", "attr": { "codec": "Av1", "stream_key": "k" } },
            "paused": true
        }],
        "speakers": []
    })));

    // The replacement keeps its predecessor's stream and pause.
    let replacement = channel_source(json!({
        "node": remote(8), "owner": "7",
        "kind": { "type": "Stream", "attr": { "codec": "H264", "stream_key": "k" } },
        "paused": true
    }));
    let swapped = state.replace_source(&remote(3), Some(&replacement));
    assert_eq!(
        swapped.removed,
        Some(flat(
            remote(3),
            "7",
            SourceType::Stream,
            Some(VideoCodec::Av1),
            Some("k"),
            true
        ))
    );
    assert_eq!(
        swapped.added,
        Some(flat(
            remote(8),
            "7",
            SourceType::Stream,
            Some(VideoCodec::H264),
            Some("k"),
            true
        ))
    );
    assert_eq!(state.source(&remote(3)), None);
    assert_eq!(
        state.source(&remote(8)).unwrap().codec,
        Some(VideoCodec::H264)
    );
    let stream: Vec<NodeId> = state
        .stream_sources(&key("k"))
        .into_iter()
        .map(|source| source.node.clone())
        .collect();
    assert_eq!(stream, [remote(8)]);

    // Replaying it changes nothing.
    let again = state.replace_source(&remote(3), Some(&replacement));
    assert_eq!(again.removed, None);
    assert_eq!(again.added, None);
}

#[test]
fn allowed_codecs_gate_video_by_codec_name() {
    let mut state = VoiceChannelState::new();
    // Nothing to check against before the first snapshot.
    assert!(state.allows_video_codec(VideoCodec::Av1));
    assert!(state.allows_video_codec(VideoCodec::H264High));

    state.set_codecs(Some(
        serde_json::from_value(json!({ "allowed": ["Vp9", "H264"], "preferred": "Vp9" })).unwrap(),
    ));
    assert!(!state.allows_video_codec(VideoCodec::Av1));
    assert!(state.allows_video_codec(VideoCodec::Vp9));
    assert!(state.allows_video_codec(VideoCodec::H264));
    // High needs its own name in the list: H264 alone is Baseline only.
    assert!(!state.allows_video_codec(VideoCodec::H264High));

    state.set_codecs(Some(
        serde_json::from_value(
            json!({ "allowed": ["Av1", "H264High", "H264"], "preferred": "Av1" }),
        )
        .unwrap(),
    ));
    assert!(state.allows_video_codec(VideoCodec::H264High));
    assert!(state.allows_video_codec(VideoCodec::H264));
    assert!(!state.allows_video_codec(VideoCodec::Vp9));

    state.reset();
    assert_eq!(state.codecs, None);
}

#[test]
fn a_high_streams_source_keeps_its_codec_name_which_is_h264s_mime_type() {
    let mut state = VoiceChannelState::new();
    state.apply_snapshot(&snapshot(json!({
        "channel_id": "1", "codecs": codecs(), "clients": ["7"], "sources": []
    })));
    let high = channel_source(json!({
        "node": "9:1", "owner": "7",
        "kind": { "type": "Stream", "attr": { "codec": "H264High", "stream_key": "k" } }
    }));
    let swapped = state.replace_source(&node("9:1"), Some(&high));
    assert_eq!(swapped.added.unwrap().codec, Some(VideoCodec::H264High));
    let codec = state.source(&node("9:1")).unwrap().codec.unwrap();
    assert_eq!(codec, VideoCodec::H264High);
    assert_eq!(video_codec_mime(codec), "video/h264");
}

#[test]
fn snowflakes_sent_as_numbers_read_as_their_strings() {
    let mut state = VoiceChannelState::new();
    state.apply_snapshot(&snapshot(json!({
        "channel_id": 5,
        "codecs": codecs(),
        "clients": [6],
        "sources": [{ "node": remote(1), "owner": 6, "kind": { "type": "Microphone" }, "paused": false }],
        "speakers": [6]
    })));
    assert_eq!(state.channel_id, Some(snowflake("5")));
    assert!(state.clients.contains(&snowflake("6")));
    assert_eq!(state.source(&remote(1)).unwrap().owner, snowflake("6"));
    assert!(state.speakers.contains(&snowflake("6")));
}

#[test]
fn speakers_are_replaced_never_merged() {
    let mut state = VoiceChannelState::new();
    let diff = state.set_speakers(&snowflakes(&["1", "2"]));
    assert_eq!(
        (diff.started, diff.stopped),
        (snowflakes(&["1", "2"]), vec![])
    );
    let diff = state.set_speakers(&snowflakes(&["2", "3"]));
    assert_eq!(
        (diff.started, diff.stopped),
        (snowflakes(&["3"]), snowflakes(&["1"]))
    );
    let diff = state.set_speakers(&[]);
    assert_eq!(
        (diff.started, diff.stopped),
        (vec![], snowflakes(&["2", "3"]))
    );
}

// ─── Codecs ──────────────────────────────────────────────────────

#[test]
fn video_codecs_map_to_and_from_mime_types() {
    assert_eq!(video_codec_for_mime("video/AV1"), Some(VideoCodec::Av1));
    assert_eq!(video_codec_for_mime("video/VP9"), Some(VideoCodec::Vp9));
    // A mime type alone is the plain codec, never High.
    assert_eq!(video_codec_for_mime("video/H264"), Some(VideoCodec::H264));
    assert_eq!(video_codec_for_mime("video/VP8"), Some(VideoCodec::Vp8));
    assert_eq!(video_codec_for_mime("video/rtx"), None);
    assert_eq!(video_codec_mime(VideoCodec::Av1), "video/av1");
    assert_eq!(video_codec_mime(VideoCodec::H264High), "video/h264");
    assert_eq!(video_codec_mime(VideoCodec::H264), "video/h264");
}

#[test]
fn an_h264_entry_is_high_by_its_profile_level_id() {
    let h264 = |profile_level_id: Option<&str>| {
        let mut parameters = json!({ "packetization-mode": 1 });
        if let Some(id) = profile_level_id {
            parameters["profile-level-id"] = json!(id);
        }
        json!({ "kind": "video", "mimeType": "video/H264", "parameters": parameters })
    };
    let rows = [
        (Some("640034"), VideoCodec::H264High),
        (Some("64001f"), VideoCodec::H264High),
        (Some("64001F"), VideoCodec::H264High),
        // Constrained High: not paired with High
        (Some("640c1f"), VideoCodec::H264),
        // High's profile_idc with a profile_iop the node's parser knows no profile for
        (Some("64401f"), VideoCodec::H264),
        (Some("64081f"), VideoCodec::H264),
        // High with a level_idc that is no H264 level
        (Some("6400ff"), VideoCodec::H264),
        (Some("640000"), VideoCodec::H264),
        (Some("64000e"), VideoCodec::H264),
        // Constrained Baseline, Baseline, Main
        (Some("42e01f"), VideoCodec::H264),
        (Some("42001f"), VideoCodec::H264),
        (Some("4d001f"), VideoCodec::H264),
        // none, or one that is not six hex digits
        (None, VideoCodec::H264),
        (Some("64"), VideoCodec::H264),
        (Some("6400zz"), VideoCodec::H264),
    ];
    for (profile_level_id, want) in rows {
        assert_eq!(
            video_codec_of(&h264(profile_level_id)),
            Some(want),
            "{profile_level_id:?}"
        );
        if let Some(id) = profile_level_id {
            assert_eq!(
                is_h264_high_profile_level_id(id),
                want == VideoCodec::H264High,
                "{id}"
            );
        }
    }
    // A profile-level-id that is a number is not one.
    assert_eq!(
        video_codec_of(
            &json!({ "mimeType": "video/H264", "parameters": { "profile-level-id": 0x640034 } })
        ),
        Some(VideoCodec::H264)
    );
    // Other codecs keep their name whatever their parameters.
    assert_eq!(
        video_codec_of(
            &json!({ "mimeType": "video/AV1", "parameters": { "profile-level-id": "640034" } })
        ),
        Some(VideoCodec::Av1)
    );
    assert_eq!(
        video_codec_of(&json!({ "mimeType": "video/VP9" })),
        Some(VideoCodec::Vp9)
    );
    assert_eq!(video_codec_of(&json!({ "mimeType": "video/rtx" })), None);
    assert_eq!(video_codec_of(&Value::Null), None);
}

#[test]
fn rtp_parameters_name_the_codec_of_their_first_codec_that_is_not_rtx() {
    let rtx = json!({ "mimeType": "video/rtx", "parameters": { "apt": 103 } });
    let high = json!({ "mimeType": "video/H264", "parameters": { "profile-level-id": "640034" } });
    let baseline =
        json!({ "mimeType": "video/H264", "parameters": { "profile-level-id": "420034" } });
    assert_eq!(
        video_codec_of_rtp_parameters(&json!({ "codecs": [rtx, high] })),
        Some(VideoCodec::H264High)
    );
    assert_eq!(
        video_codec_of_rtp_parameters(&json!({ "codecs": [baseline, rtx] })),
        Some(VideoCodec::H264)
    );
    assert_eq!(
        video_codec_of_rtp_parameters(&json!({ "codecs": [{ "mimeType": "video/AV1" }] })),
        Some(VideoCodec::Av1)
    );
    assert_eq!(
        video_codec_of_rtp_parameters(&json!({ "codecs": [rtx] })),
        None
    );
    assert_eq!(video_codec_of_rtp_parameters(&Value::Null), None);
}

#[test]
fn source_types_map_to_media_kinds() {
    assert!(SourceType::Microphone.is_audio());
    assert!(SourceType::StreamAudio.is_audio());
    assert!(!SourceType::Webcam.is_audio());
    assert!(!SourceType::Stream.is_audio());
}

// ─── Close codes and tickets ─────────────────────────────────────

#[test]
fn one_close_code_table_for_both_sockets_by_action() {
    // The numbers are the server's utils::CloseCode; 4002 means one thing on each socket.
    let codes: Vec<u16> = CloseCode::ALL.into_iter().map(CloseCode::code).collect();
    assert_eq!(
        codes,
        [
            1001, 4000, 4001, 4002, 4002, 4003, 4004, 4005, 4006, 4007, 4008, 4009, 4010, 4011
        ]
    );
    for socket in [Socket::Events, Socket::Voice] {
        let action = |code: Option<u16>| classify_close(socket, code).action;
        // A dropped connection resumes: /ws its event stream, /voice its session.
        for code in [Some(1006), Some(1005), Some(1000), None] {
            assert_eq!(
                action(code),
                CloseAction::Resume,
                "{socket:?} code {code:?}"
            );
        }
        // A new session (op 14, then Identify): a refused ticket or resume, a frame the server
        // couldn't read, the node's E2EE failing.
        assert_eq!(action(Some(4003)), CloseAction::Fresh);
        assert_eq!(action(Some(4001)), CloseAction::Fresh);
        assert_eq!(action(Some(4009)), CloseAction::Fresh);
        assert_eq!(action(Some(4008)), CloseAction::IfInVoice);
        // Another connection took over, or a moderator acted: never come back on our own.
        assert_eq!(action(Some(4004)), CloseAction::Stop);
        assert_eq!(action(Some(4006)), CloseAction::Stop);
        assert_eq!(action(Some(4007)), CloseAction::Stop);
        assert_eq!(action(Some(4000)), CloseAction::Update);
        assert_eq!(
            classify_close(socket, Some(4004)).code,
            Some(CloseCode::Replaced)
        );
        assert_eq!(classify_close(socket, Some(4999)).code, None);
    }

    // 4002: the event socket refused our token; the voice socket got no first frame in its 30 s,
    // which a new ticket and a prompt Identify answer.
    let events = classify_close(Socket::Events, Some(4002));
    assert_eq!(events.code, Some(CloseCode::AuthFailed));
    assert_eq!(events.action, CloseAction::Reauth);
    let voice = classify_close(Socket::Voice, Some(4002));
    assert_eq!(voice.code, Some(CloseCode::IdentifyTimeout));
    assert_eq!(voice.action, CloseAction::Fresh);
    assert!(voice.reason.contains("30 s"));

    // A shutdown, a missed heartbeat, a rate limit or a server error: the event socket resumes
    // its event stream. The voice node ends the session on every close it sends with a code, so
    // a Resume there would only be refused: a new ticket at once.
    for code in [1001, 4005, 4010, 4011] {
        assert_eq!(
            classify_close(Socket::Events, Some(code)).action,
            CloseAction::Resume,
            "events code {code}"
        );
        assert_eq!(
            classify_close(Socket::Voice, Some(code)).action,
            CloseAction::Fresh,
            "voice code {code}"
        );
    }
}

/// Every close the voice node sends, by the code it sends (crates/pylon-voice/src/signal.rs and
/// signal/proto/v1.rs): none of them leaves a session to resume.
#[test]
fn no_close_the_voice_node_sends_asks_for_a_resume() {
    for code in [
        1001, 4000, 4001, 4002, 4003, 4004, 4006, 4008, 4009, 4010, 4011,
    ] {
        let class = classify_close(Socket::Voice, Some(code));
        assert!(class.code.is_some(), "code {code}");
        assert_ne!(class.action, CloseAction::Resume, "code {code}");
        // Reauth is the event socket's: the voice socket's callers have no answer to it.
        assert_ne!(class.action, CloseAction::Reauth, "code {code}");
    }
}

#[test]
fn ticket_refusals_are_told_apart_by_their_code() {
    assert_eq!(
        voice_ticket_error("not_in_voice"),
        Some(VoiceTicketError::NotInVoice)
    );
    assert_eq!(
        voice_ticket_error("voice_unavailable"),
        Some(VoiceTicketError::VoiceUnavailable)
    );
    assert_eq!(voice_ticket_error("already_streaming"), None);
    // The old message text is not a code.
    assert_eq!(voice_ticket_error("Voice media is unavailable"), None);
}

#[test]
fn a_snowflake_reads_as_the_number_it_names_while_that_fits_a_u64() {
    assert_eq!(
        snowflake("383686472366030848").as_u64(),
        Some(383_686_472_366_030_848)
    );
    assert_eq!(snowflake("18446744073709551615").as_u64(), Some(u64::MAX));
    assert_eq!(snowflake("18446744073709551616").as_u64(), None);
    assert_eq!(snowflake("007").as_u64(), Some(7));
}

// ─── Refusals no request could claim ─────────────────────────────

/// A matcher whose session is ready.
fn ready_harness() -> Harness {
    let mut h = Harness::new();
    h.matcher
        .request(Request::Identify {
            ticket: "ticket".into(),
        })
        .unwrap();
    h.reply(json!({ "RoutingParams": { "router_capabilities": { "codecs": [] } } }));
    h.matcher
        .request(Request::SetCapabilities {
            capabilities: json!({}),
            e2ee_formats: vec![1],
        })
        .unwrap();
    h.reply(json!({ "Channel": {
        "channel_id": "1", "codecs": codecs(), "clients": [], "sources": [], "speakers": []
    } }));
    h.clear_sent();
    h
}

#[test]
fn speaking_is_not_sent_before_the_session_is_ready_nor_with_a_bit_the_node_does_not_know() {
    // The node refuses both on the session, where no request could claim the refusal: SetSpeaking
    // is sent and forgotten.
    let mut h = Harness::new();
    assert_eq!(
        h.matcher.notify(Request::SetSpeaking {
            flags: SpeakingFlags::MICROPHONE
        }),
        Err(MatcherError::NotReady("SetSpeaking"))
    );
    assert!(h.sent().is_empty());
    let mut h = ready_harness();
    assert_eq!(
        h.matcher.notify(Request::SetSpeaking {
            flags: SpeakingFlags(0b10)
        }),
        Err(MatcherError::UnknownSpeakingFlags(0b10))
    );
    assert!(h.sent().is_empty());
    for flags in [SpeakingFlags::MICROPHONE, SpeakingFlags::default()] {
        h.matcher.notify(Request::SetSpeaking { flags }).unwrap();
    }
    assert_eq!(h.sent().len(), 2);
}

#[test]
fn a_node_request_aimed_at_a_transport_is_refused_on_the_transport_and_claimed() {
    let mut h = ready_harness();
    let configured = h
        .matcher
        .request_synced(configure_sink(4, paused(false)))
        .unwrap();
    // pylon-sfu `not_a_sink`: the id is one of our transports.
    assert!(h.reply(
        json!({ "Error": { "object": { "Transport": 4 }, "code": "InvalidArgument", "message": "node is not a sink" } })
    ));
    let callback = h.matcher.last_id().0;
    h.reply(json!({ "Done": { "callback": callback } }));
    let refused = h.failure(configured);
    assert_eq!(refused.request, "ConfigureSink");
    assert_eq!(refused.error.object, ErrorObject::Transport(LocalId(4)));
}

#[test]
fn a_transport_request_aimed_at_a_sink_or_source_is_refused_on_it_and_claimed() {
    // pylon-sfu `check_is_transport`: the id is one of our sinks or sources.
    for object in [json!({ "Sink": 6 }), json!({ "Source": 6 })] {
        let mut h = ready_harness();
        let restarted = h
            .matcher
            .request(Request::RestartIce {
                transport: LocalId(6),
            })
            .unwrap();
        assert!(h.reply(
            json!({ "Error": { "object": object, "code": "InvalidArgument", "message": "not a transport" } })
        ));
        assert_eq!(h.failure(restarted).request, "RestartIce");
    }
}

#[test]
fn a_refusal_on_the_session_is_claimed_only_by_set_capabilities_and_group_requests() {
    // A create refused for its id (above every earlier one, or in the node's range), a target
    // the node never saw, a request before ready: all named on the session. Nothing claims them;
    // the caller ends the session, which settles every request.
    let mut h = ready_harness();
    let (created, _) = h
        .matcher
        .create(Create::Transport {
            direction: Direction::Send,
        })
        .unwrap();
    let configured = h
        .matcher
        .request_synced(configure_sink(77, paused(false)))
        .unwrap();
    for message in [
        "new id 3 must be above every earlier id",
        "no node 77",
        "session not ready",
    ] {
        assert!(!h.reply(
            json!({ "Error": { "object": "Session", "code": "InvalidArgument", "message": message } })
        ));
    }
    assert_eq!(h.outcome(created), None);
    assert_eq!(h.outcome(configured), None);
    h.matcher.close("a new session");
    assert!(matches!(h.outcome(created), Some(Outcome::Closed(_))));
    assert!(matches!(h.outcome(configured), Some(Outcome::Closed(_))));
}
