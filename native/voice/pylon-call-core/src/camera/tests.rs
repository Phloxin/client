// The camera against a scripted node, devices and engine: each does what the real one does with a
// request, as far as the camera can tell, and its answers wait in one queue until a test hands
// them over. Time is a number the tests move.
//
// The log has what the camera did, in order within each of the media and the node; what one entry
// did on both is logged in that order, since they are separate queues.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use pylon_media::{CloseReason, IceRestartOutcome, IceState, RouteLost};
use pylon_voice_e2ee::{EngineKey, KEY_LEN};

use super::*;
use crate::uplink::{Sending, SendingCamera, Uplink};

/// The camera with its real devices and engines.
#[path = "live_tests.rs"]
mod live_tests;

const SECOND: Duration = Duration::from_secs(1);

enum News {
    Node(ServerMessage),
    Media(CameraInput),
}

/// The cameras and engines.
struct FakeMedia {
    log: Vec<String>,
    answers: Vec<CameraInput>,
    /// The open devices.
    cameras: BTreeMap<u64, CameraDevice>,
    /// Each open engine, and the camera its source runs on.
    engines: BTreeMap<u64, Option<u64>>,
    /// What the next opened cameras say; one after them gives pictures of `size`.
    opens: VecDeque<Option<DeviceNews>>,
    size: (u32, u32),
    /// Why the next camera cannot even start to open, or the next engine.
    refuses_camera: Option<String>,
    refuses_engine: Option<String>,
    /// Whether engines close when told to.
    closes: bool,
}

impl Default for FakeMedia {
    fn default() -> Self {
        Self {
            log: Vec::new(),
            answers: Vec::new(),
            cameras: BTreeMap::new(),
            engines: BTreeMap::new(),
            opens: VecDeque::new(),
            size: (1280, 720),
            refuses_camera: None,
            refuses_engine: None,
            closes: true,
        }
    }
}

fn stats((width, height): (u32, u32)) -> Stats {
    Stats {
        codec: "H264",
        encoded_width: Some(width),
        encoded_height: Some(height),
        hardware: Some(false),
        ..Stats::default()
    }
}

fn source_failed(message: &str) -> Event {
    let message = message.to_owned();
    Event::Call(CallNews::SourceFailed { message })
}

impl FakeMedia {
    fn say(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
    }

    fn known(&self, id: SenderId) -> Result<(), String> {
        self.engines
            .contains_key(&id.0)
            .then_some(())
            .ok_or_else(|| "the engine has stopped".into())
    }

    /// A source over `camera` runs on engine `id`.
    fn runs(&mut self, id: SenderId, camera: CameraId) -> Result<(), String> {
        self.known(id)?;
        assert!(
            self.cameras.contains_key(&camera.0),
            "a source over a closed camera"
        );
        self.engines.insert(id.0, Some(camera.0));
        let report = Event::Stats(stats(self.size));
        self.answers.push(CameraInput::Engine(id, Box::new(report)));
        Ok(())
    }
}

/// The media side a `World` runs with.
trait WorldMedia {
    fn camera(&mut self) -> &mut dyn CameraMedia;
    /// What was asked of it since the last time.
    fn take_log(&mut self) -> Vec<String>;
    /// What it told since the last time.
    fn take_answers(&mut self) -> Vec<CameraInput>;
    /// What of a camera is still there.
    fn left(&self) -> Option<&'static str>;
}

impl WorldMedia for FakeMedia {
    fn camera(&mut self) -> &mut dyn CameraMedia {
        self
    }

    fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn take_answers(&mut self) -> Vec<CameraInput> {
        std::mem::take(&mut self.answers)
    }

    fn left(&self) -> Option<&'static str> {
        if !self.cameras.is_empty() {
            Some("a camera")
        } else {
            (!self.engines.is_empty()).then_some("an engine")
        }
    }
}

impl CameraMedia for FakeMedia {
    fn open_camera(&mut self, id: CameraId, device: &CameraDevice) -> Result<(), String> {
        if let Some(reason) = self.refuses_camera.take() {
            return Err(reason);
        }
        let name = match device {
            CameraDevice::Default => "default",
            CameraDevice::Named(id) => id,
            CameraDevice::Synthetic => "drawn",
        };
        self.say(format!("open {name}"));
        self.cameras.insert(id.0, device.clone());
        let (width, height) = self.size;
        let news = self
            .opens
            .pop_front()
            .unwrap_or(Some(DeviceNews::Ready { width, height }));
        self.answers
            .extend(news.map(|news| CameraInput::Device(id, news)));
        Ok(())
    }

    fn close_camera(&mut self, id: CameraId) {
        let device = self.cameras.remove(&id.0).expect("closed twice");
        self.say(match device {
            CameraDevice::Named(id) => format!("close {id}"),
            _ => "close camera".into(),
        });
        for (engine, source) in &mut self.engines {
            if source.take_if(|source| *source == id.0).is_some() {
                let event = Box::new(source_failed("the source ended"));
                self.answers
                    .push(CameraInput::Engine(SenderId(*engine), event));
            }
        }
    }

    fn open_engine(&mut self, id: SenderId, params: OpenParams) -> Result<Opened, String> {
        if let Some(reason) = self.refuses_engine.take() {
            return Err(reason);
        }
        let e2ee = params.e2ee.expect("a camera is sealed");
        assert_eq!((e2ee.source.tag, e2ee.source.stream_key), (2, None));
        assert_eq!(params.audio, None);
        self.say(format!(
            "engine {} {}k to {}k kid {} key {}",
            params.video.codec.name(),
            params.video.start_bitrate / 1000,
            params.video.max_bitrate / 1000,
            e2ee.kid,
            e2ee.epoch,
        ));
        self.engines.insert(id.0, None);
        self.answers
            .push(CameraInput::Engine(id, Box::new(Event::Connected)));
        Ok(Opened {
            dtls_parameters: json!({ "role": "client" }),
            rtp_parameters: json!({ "encodings": [{ "rid": "r0" }, { "rid": "r1" }] }),
            audio_rtp_parameters: None,
            audio_error: None,
        })
    }

    fn single_layer(&mut self, id: SenderId) -> Result<Value, String> {
        self.known(id)?;
        self.say("one layer");
        Ok(json!({ "encodings": [{ "rid": "r1" }] }))
    }

    fn start(&mut self, id: SenderId, camera: CameraId) -> Result<(), String> {
        self.say("start");
        self.runs(id, camera)
    }

    fn replace_source(&mut self, id: SenderId, camera: CameraId) -> Result<(), String> {
        self.say("replace source");
        self.runs(id, camera)
    }

    fn set_key(&mut self, id: SenderId, key: &SendingKey) -> Result<(), String> {
        self.known(id)?;
        self.say(format!("key {}", key.epoch));
        Ok(())
    }

    fn set_layers(&mut self, id: SenderId, caps: LayerCaps) -> Result<(), String> {
        self.known(id)?;
        self.say(format!(
            "caps {} {:?} seek {}",
            caps.small_bps, caps.large_bps, caps.seek_bps
        ));
        Ok(())
    }

    fn set_paused(&mut self, id: SenderId, paused: bool) -> Result<(), String> {
        self.known(id)?;
        self.say(if paused { "pause" } else { "resume" });
        Ok(())
    }

    fn request_key_frame(&mut self, id: SenderId) -> Result<(), String> {
        self.known(id)?;
        self.say("key frame");
        Ok(())
    }

    fn restart_ice(&mut self, id: SenderId, ice_parameters: &Value) -> Result<(), String> {
        self.known(id)?;
        self.say(format!("restart ice {}", ice_parameters["password"]));
        Ok(())
    }

    fn close_engine(&mut self, id: SenderId) {
        self.engines.remove(&id.0).expect("closed twice");
        self.say("close engine");
        if self.closes {
            self.answers.push(CameraInput::EngineClosed(id));
        }
    }
}

/// The call's encryption.
#[derive(Default)]
struct FakeKeys {
    held: BTreeSet<u64>,
    next: u64,
    epoch: Option<u8>,
    none_left: bool,
}

fn key(epoch: u8) -> SendingKey {
    SendingKey {
        format: 1,
        epoch,
        key: [epoch; KEY_LEN],
    }
}

impl ShareKeys for FakeKeys {
    fn register(&mut self) -> Result<EngineKey, EngineKeyError> {
        let epoch = self.epoch.ok_or(EngineKeyError::NotSending)?;
        if self.none_left {
            return Err(EngineKeyError::NoKid);
        }
        self.next += 1;
        self.held.insert(self.next);
        Ok(EngineKey {
            engine: EngineId(self.next),
            kid: self.next as u8,
            counter: 5,
            key: key(epoch),
        })
    }

    fn release(&mut self, engine: EngineId) {
        assert!(self.held.remove(&engine.0), "{engine:?} released twice");
    }
}

type Connects = Box<dyn FnMut(&Value)>;

/// The node.
#[derive(Default)]
struct Server {
    transports: BTreeSet<LocalId>,
    sources: BTreeMap<LocalId, LocalId>,
    /// The parameters of each transport it makes.
    transport: Value,
    /// Hears the DTLS parameters a transport is connected with.
    connects: Option<Connects>,
    /// The requests refused the next time they come, by name, with the code.
    refuses: VecDeque<(&'static str, ErrorCode)>,
}

fn message(value: Value) -> ServerMessage {
    serde_json::from_value(value).unwrap()
}

impl Server {
    /// Handles a request: its line for the log, and what comes back.
    fn node(&mut self, request: &Request) -> (String, Vec<ServerMessage>) {
        let refused = self
            .refuses
            .front()
            .is_some_and(|(name, _)| *name == request.name());
        let code = refused.then(|| self.refuses.pop_front().unwrap().1);
        let error = |object: Value, code: ErrorCode| {
            message(json!({ "Error": { "object": object, "code": code, "message": "refused" } }))
        };
        let line = request.name().to_string();
        match request {
            Request::CreateTransport { new_transport, .. } => {
                let id = *new_transport;
                if let Some(code) = code {
                    return (line, vec![error(json!({ "Transport": id }), code)]);
                }
                self.transports.insert(id);
                assert_eq!(self.transports.len(), 1, "a camera has one transport");
                let answer =
                    json!({ "Transport": { "transport": id, "parameters": self.transport } });
                (line, vec![message(answer)])
            }
            Request::ConnectTransport {
                transport,
                transport_parameters,
            } => {
                if let Some(code) = code {
                    return (line, vec![error(json!({ "Transport": transport }), code)]);
                }
                if let Some(connects) = &mut self.connects {
                    connects(&transport_parameters.dtls_parameters);
                }
                let answer = json!({ "TransportConnected": { "transport": transport } });
                (line, vec![message(answer)])
            }
            Request::RestartIce { transport } => {
                if let Some(code) = code {
                    return (line, vec![error(json!({ "Transport": transport }), code)]);
                }
                let answer = json!({ "IceRestarted": {
                    "transport": transport, "ice_parameters": { "password": "p" }
                }});
                (line, vec![message(answer)])
            }
            Request::CloseTransport { transport } => {
                assert!(self.transports.remove(transport), "no such transport");
                let nodes: Vec<LocalId> = self
                    .sources
                    .extract_if(.., |_, on| on == transport)
                    .map(|(node, _)| node)
                    .collect();
                let closed =
                    (!nodes.is_empty()).then(|| message(json!({ "Closed": { "nodes": nodes } })));
                let answer = message(json!({ "TransportClosed": { "transport": transport } }));
                (line, closed.into_iter().chain([answer]).collect())
            }
            Request::CreateSource {
                new_node,
                transport,
                kind,
                rtp_parameters,
                replaces,
                stream_key,
            } => {
                assert_eq!(
                    (kind, replaces, stream_key),
                    (&SourceType::Webcam, &None, &None)
                );
                assert!(self.transports.contains(transport));
                let rids: Vec<&str> = rtp_parameters["encodings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|encoding| encoding["rid"].as_str().unwrap())
                    .collect();
                let line = format!("CreateSource {}", rids.join(" "));
                if let Some(code) = code {
                    return (line, vec![error(json!({ "Source": new_node }), code)]);
                }
                self.sources.insert(*new_node, *transport);
                assert_eq!(self.sources.len(), 1, "a camera has one source");
                let kind = json!({ "type": kind, "attr": { "codec": "H264" } });
                let answer = json!({ "Source": { "node": new_node, "kind": kind } });
                (line, vec![message(answer)])
            }
            Request::SetSourcePaused { paused, .. } => (format!("{line} {paused}"), vec![]),
            Request::Close { node } => {
                let there = self.sources.remove(node).is_some();
                let closed = message(json!({ "Closed": { "nodes": [node] } }));
                (line, if there { vec![closed] } else { vec![] })
            }
            Request::Sync { callback } => (
                line,
                vec![message(json!({ "Done": { "callback": callback } }))],
            ),
            other => panic!("the camera sent {}", other.name()),
        }
    }
}

struct World<M = FakeMedia> {
    now: Instant,
    camera: Camera,
    matcher: RequestMatcher,
    budget: TransportBudget,
    media: M,
    /// The router's capabilities, as the node sends them.
    router: Value,
    keys: FakeKeys,
    server: Server,
    /// What was answered and told, not handed to the camera yet.
    inbox: VecDeque<News>,
    log: Vec<String>,
    told: Vec<CameraEvent>,
}

fn ready_matcher() -> RequestMatcher {
    let mut matcher = RequestMatcher::default();
    matcher
        .request(Request::Identify { ticket: "t".into() })
        .unwrap();
    matcher.handle(&message(json!({ "RoutingParams": {
        "router_capabilities": { "codecs": [], "headerExtensions": [] }
    }})));
    matcher
        .request(Request::SetCapabilities {
            capabilities: json!({}),
            e2ee_formats: vec![1],
        })
        .unwrap();
    matcher.handle(&message(json!({ "Channel": { "channel_id": "10" } })));
    matcher.take_settled();
    matcher.take_outgoing();
    matcher
}

fn codecs(allowed: &[pylon_voice_signal::VideoCodec]) -> ChannelCodecs {
    ChannelCodecs {
        allowed: allowed.to_vec(),
        preferred: allowed[0],
    }
}

fn channel(id: &str) -> Snowflake {
    Snowflake::parse(id).unwrap()
}

fn ended(reason: &str) -> CameraEvent {
    CameraEvent::Notice(camera_ended(reason))
}

fn unchanged(reason: &str) -> CameraEvent {
    CameraEvent::Notice(Notice::ShareUnchanged {
        source: VideoSource::Camera,
        reason: reason.into(),
    })
}

fn live(paused: bool, (width, height): (u32, u32)) -> CameraEvent {
    CameraEvent::State(ShareState::Live {
        paused,
        options: None,
        preview: None,
        codec: "H264".into(),
        hardware: false,
        width,
        height,
    })
}

const HD: (u32, u32) = (1280, 720);
const OFF: CameraEvent = CameraEvent::State(ShareState::Off);
const STARTING: CameraEvent = CameraEvent::State(ShareState::Starting);
const NOTHING: [&str; 0] = [];

impl World {
    /// In a channel, keyed, with no camera.
    fn new() -> Self {
        let transport = json!({ "id": "t" });
        let camera = Camera::new(None, false);
        Self::with_media(camera, FakeMedia::default(), json!({}), transport)
    }

    /// A camera that is live, what led there forgotten.
    fn live() -> Self {
        let mut world = Self::new();
        world.start();
        world.settle();
        world.forget();
        world
    }

    /// A live camera that is paused.
    fn paused() -> Self {
        let mut world = Self::live();
        world.pause(true);
        world.settle();
        world.forget();
        world
    }
}

impl<M: WorldMedia> World<M> {
    /// In a channel, keyed, with `camera` not started.
    fn with_media(camera: Camera, media: M, router: Value, transport: Value) -> Self {
        let mut world = Self {
            now: Instant::now(),
            camera,
            matcher: ready_matcher(),
            budget: TransportBudget::new(),
            media,
            router,
            keys: FakeKeys {
                epoch: Some(1),
                ..FakeKeys::default()
            },
            server: Server {
                transport,
                ..Server::default()
            },
            inbox: VecDeque::new(),
            log: Vec::new(),
            told: Vec::new(),
        };
        let router = world.router.clone();
        world.with(|camera, cx| {
            camera.set_router_capabilities(router, cx);
            camera.set_channel(&channel("10"), cx);
            camera.sending_key(Some(key(1)), cx);
            camera.media_ready(true, cx);
        });
        world.log.clear();
        world
    }

    fn forget(&mut self) {
        assert!(self.is_live(), "not live: {:?}", self.log);
        self.log.clear();
        self.told.clear();
    }

    fn is_live(&self) -> bool {
        matches!(self.camera.shown, ShareState::Live { .. })
    }

    /// One entry into the camera, and then what it asked for goes where it goes.
    fn with<T>(&mut self, entry: impl FnOnce(&mut Camera, &mut Cx<'_>) -> T) -> T {
        let mut cx = Cx {
            now: self.now,
            matcher: &mut self.matcher,
            budget: &mut self.budget,
            keys: &mut self.keys,
            media: self.media.camera(),
        };
        let result = entry(&mut self.camera, &mut cx);
        self.pump();
        result
    }

    /// What was asked for goes where it goes, and what came back into the inbox.
    fn pump(&mut self) {
        self.log.append(&mut self.media.take_log());
        if !self.matcher.is_detached() {
            for request in self.matcher.take_outgoing() {
                let (line, answers) = self.server.node(&request);
                if line != "Sync" {
                    self.log.push(line);
                }
                self.inbox.extend(answers.into_iter().map(News::Node));
            }
        }
        self.inbox
            .extend(self.media.take_answers().into_iter().map(News::Media));
        self.told.append(&mut self.camera.take_events());
    }

    /// Hands over the oldest answer.
    fn step(&mut self) -> bool {
        let Some(news) = self.inbox.pop_front() else {
            return false;
        };
        match news {
            News::Node(message) => {
                self.matcher.handle(&message);
                if let ServerMessage::Closed { nodes } = &message {
                    self.with(|camera, cx| camera.closed(nodes, cx));
                }
                for settled in self.matcher.take_settled() {
                    self.with(|camera, cx| camera.settled(&settled, cx));
                }
            }
            News::Media(input) => self.with(|camera, cx| camera.input(input, cx)),
        }
        true
    }

    fn settle(&mut self) {
        let mut steps = 0;
        while self.step() {
            steps += 1;
            assert!(steps < 500, "it never comes to rest: {:?}", self.log);
        }
    }

    fn start(&mut self) {
        self.with(|camera, cx| camera.start(cx));
    }

    fn stop(&mut self) {
        self.with(|camera, cx| camera.stop(cx));
    }

    fn pause(&mut self, paused: bool) {
        self.with(|camera, cx| camera.pause(paused, cx));
    }

    fn device(&mut self, id: &str) {
        self.with(|camera, cx| camera.set_device(Some(id.into()), cx));
    }

    fn tick(&mut self) {
        self.with(|camera, cx| camera.tick(cx));
    }

    fn engine(&mut self, event: Event) {
        let sender = self.camera.sender().expect("no engine");
        self.with(|camera, cx| camera.input(CameraInput::Engine(sender, Box::new(event)), cx));
    }

    /// News of the running camera, or of the one to take its place.
    fn camera_says(&mut self, next: bool, news: DeviceNews) {
        let run = self.camera.run.as_ref().expect("no camera");
        let device = if next { &run.next } else { &run.device };
        let id = device.as_ref().expect("no such device").id;
        self.with(|camera, cx| camera.input(CameraInput::Device(id, news), cx));
    }

    /// Moves the time to the camera's next deadline and acts on it.
    fn next_deadline(&mut self) -> Duration {
        let at = self.camera.deadline().expect("nothing is due");
        let after = at.saturating_duration_since(self.now);
        self.now = at;
        self.tick();
        assert_ne!(
            self.camera.deadline(),
            Some(at),
            "a deadline acted on stays"
        );
        after
    }

    fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn take_told(&mut self) -> Vec<CameraEvent> {
        std::mem::take(&mut self.told)
    }

    /// The voice session is gone and everything of it on the node; a new one is ready.
    fn new_session(&mut self) {
        self.lose_session();
        self.enter_session();
    }

    fn enter_session(&mut self) {
        self.matcher = ready_matcher();
        let router = self.router.clone();
        self.with(|camera, cx| {
            camera.set_router_capabilities(router, cx);
            camera.set_channel(&channel("10"), cx);
            camera.tick(cx);
        });
    }

    fn lose_session(&mut self) {
        self.matcher.close("gone");
        self.matcher.take_settled();
        self.budget.reset();
        self.inbox.retain(|news| !matches!(news, News::Node(_)));
        self.server.sources.clear();
        self.server.transports.clear();
        self.with(|camera, cx| camera.session_ended(cx));
    }

    /// Nothing of a camera is left anywhere.
    fn assert_clean(&mut self, when: &str) {
        let log = &self.log;
        assert!(
            self.server.transports.is_empty() && self.server.sources.is_empty(),
            "{when}: something is left on the node: {log:?}"
        );
        assert_eq!(
            self.budget.state(TransportSlot::Camera),
            SlotState::Empty,
            "{when}: {log:?}"
        );
        assert!(
            self.keys.held.is_empty(),
            "{when}: a key id is left: {log:?}"
        );
        assert_eq!(self.media.left(), None, "{when}: {log:?}");
        assert_eq!(self.camera.shown, ShareState::Off, "{when}: {log:?}");
        assert_eq!(self.camera.deadline(), None, "{when}: {log:?}");
    }
}

// ─── From asked for to live ──────────────────────────────────────

const ENGINE: &str = "engine H264 1100k to 1100k kid 1 key 1";

#[test]
fn a_camera_goes_live_step_by_step() {
    let mut world = World::new();
    world.start();
    assert_eq!(world.take_log(), ["open default"]);
    assert_eq!(world.take_told(), [STARTING]);
    assert_eq!(world.budget.active_count(), 0, "nothing before the device");
    world.step();
    assert_eq!(world.take_log(), ["CreateTransport"]);
    assert_eq!(world.budget.active_count(), 1);
    world.step();
    assert_eq!(world.take_log(), [ENGINE, "ConnectTransport"]);
    assert!(!world.camera.sends(), "not before its transport connects");
    world.step();
    assert_eq!(world.take_log(), ["CreateSource r0 r1"]);
    world.step();
    assert_eq!(world.take_log(), NOTHING);
    assert!(world.camera.sends());
    world.step();
    assert_eq!(world.take_log(), ["start"]);
    assert_eq!(world.take_told(), []);
    world.step();
    assert_eq!(world.take_told(), [live(false, HD)]);
    assert!(!world.step());
    assert_eq!(world.camera.stats().unwrap().codec, "H264");
}

#[test]
fn a_start_while_a_camera_is_sent_changes_nothing() {
    let mut world = World::live();
    world.start();
    assert_eq!(world.take_log(), NOTHING);
    assert_eq!(world.take_told(), []);
}

#[test]
fn a_camera_is_refused_before_it_opens_when_it_could_not_be_sent() {
    use pylon_voice_signal::VideoCodec as C;
    let refused = |prepare: &dyn Fn(&mut World), reason: &str| {
        let mut world = World::new();
        prepare(&mut world);
        world.start();
        assert_eq!(world.take_log(), NOTHING);
        assert_eq!(world.take_told(), [ended(reason)]);
        world.assert_clean(reason);
    };
    refused(
        &|world| {
            let list = codecs(&[C::H264High, C::Vp8]);
            world.with(|camera, cx| camera.set_codecs(Some(&list), cx));
        },
        "this channel does not take H264, which a camera is sent in",
    );
    refused(
        &|world| world.with(|camera, cx| camera.sending_key(None, cx)),
        "the call's encryption is not ready yet",
    );
    refused(
        &|world| world.with(|camera, cx| camera.media_ready(false, cx)),
        "the call's encryption is not ready yet",
    );
    refused(
        &|world| world.matcher = RequestMatcher::default(),
        "not connected to the call",
    );
    refused(
        &|world| world.media.refuses_camera = Some("no camera".into()),
        "no camera",
    );
    refused(
        &|world| world.device("synthetic"),
        "test sources are not allowed here",
    );
}

#[test]
fn the_drawn_camera_is_opened_where_tests_may() {
    let mut world = World::new();
    world.camera.test_sources = true;
    world.device("synthetic");
    world.start();
    assert_eq!(world.take_log(), ["open drawn"]);
}

#[test]
fn a_camera_that_fails_or_gives_no_picture_for_ten_seconds_ends_with_its_reason() {
    let mut world = World::new();
    world.media.opens = [Some(DeviceNews::Ended("in use".into()))].into();
    world.start();
    world.settle();
    assert_eq!(world.take_told(), [STARTING, ended("in use"), OFF]);
    world.assert_clean("a camera in use");

    world.media.opens = [None].into();
    world.start();
    world.settle();
    assert_eq!(world.next_deadline(), SECOND * 10);
    assert_eq!(
        world.take_told(),
        [STARTING, ended("the camera gives no picture"), OFF]
    );
    world.assert_clean("a camera without pictures");
}

#[test]
fn a_node_that_refuses_two_layers_is_asked_once_more_with_the_large_one_alone() {
    let mut world = World::new();
    world.server.refuses = [("CreateSource", ErrorCode::InvalidArgument)].into();
    world.start();
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "open default",
            "CreateTransport",
            ENGINE,
            "ConnectTransport",
            "CreateSource r0 r1",
            "one layer",
            "CreateSource r1",
            "start",
        ]
    );
    assert_eq!(world.take_told(), [STARTING, live(false, HD)]);
    assert!(world.camera.one_layer());
}

#[test]
fn a_node_that_refuses_the_one_layer_too_ends_the_camera_with_its_text() {
    let mut world = World::new();
    let refusal = ("CreateSource", ErrorCode::InvalidArgument);
    world.server.refuses = [refusal, refusal].into();
    world.start();
    world.settle();
    let sources = world
        .log
        .iter()
        .filter(|line| line.contains("CreateSource"));
    assert_eq!(sources.count(), 2);
    let [
        _,
        CameraEvent::Notice(Notice::ShareEnded { reason, .. }),
        OFF,
    ] = &world.told[..]
    else {
        panic!("{:?}", world.told);
    };
    assert!(reason.as_ref().unwrap().contains("refused"), "{reason:?}");
    world.assert_clean("after both refusals");
}

#[test]
fn any_other_refusal_of_the_node_ends_the_camera_at_once() {
    for refusal in [
        ("CreateTransport", ErrorCode::Internal),
        ("ConnectTransport", ErrorCode::InvalidArgument),
        ("CreateSource", ErrorCode::Denied),
        ("CreateSource", ErrorCode::Internal),
    ] {
        let mut world = World::new();
        world.server.refuses = [refusal].into();
        world.start();
        world.settle();
        assert!(!world.log.contains(&"one layer".into()));
        assert!(
            matches!(
                &world.told[..],
                [
                    _,
                    CameraEvent::Notice(Notice::ShareEnded {
                        source: VideoSource::Camera,
                        reason: Some(_)
                    }),
                    OFF
                ]
            ),
            "{refusal:?}: {:?}",
            world.told
        );
        world.assert_clean(refusal.0);
    }
}

#[test]
fn a_camera_too_small_for_two_layers_is_published_with_one() {
    for (size, layers) in [
        ((640, 360), "CreateSource r0 r1"),
        ((638, 360), "CreateSource r1"),
        ((640, 358), "CreateSource r1"),
    ] {
        let mut world = World::new();
        world.media.size = size;
        world.start();
        world.settle();
        assert!(
            world.log.contains(&layers.into()),
            "{size:?}: {:?}",
            world.log
        );
        assert_eq!(world.told.last(), Some(&live(false, size)));
    }
}

#[test]
fn an_engine_that_does_not_open_or_gets_no_key_id_ends_the_camera() {
    let mut world = World::new();
    world.media.refuses_engine = Some("no socket".into());
    world.start();
    world.settle();
    assert_eq!(
        world.take_told(),
        [
            STARTING,
            ended("the camera's engine did not open: no socket"),
            OFF
        ]
    );
    world.assert_clean("without an engine");

    world.keys.none_left = true;
    world.start();
    world.settle();
    assert!(matches!(
        &world.take_told()[..],
        [_, CameraEvent::Notice(_), OFF]
    ));
    world.assert_clean("without a key id");
}

#[test]
fn without_a_sending_key_the_engine_waits_and_opens_with_the_one_that_comes() {
    let mut world = World::new();
    world.start();
    world.step();
    world.keys.epoch = None;
    world.with(|camera, cx| camera.sending_key(None, cx));
    world.settle();
    assert_eq!(world.take_log(), ["open default", "CreateTransport"]);
    world.keys.epoch = Some(2);
    world.with(|camera, cx| camera.sending_key(Some(key(2)), cx));
    world.settle();
    assert_eq!(
        world.take_log()[0],
        "engine H264 1100k to 1100k kid 1 key 2"
    );
    assert!(world.is_live());
}

#[test]
fn an_engine_opened_while_no_media_may_flow_is_paused_before_its_source_starts() {
    let mut world = World::new();
    world.start();
    world.step();
    world.with(|camera, cx| camera.media_ready(false, cx));
    world.settle();
    let log = world.take_log();
    let at = |what: &str| log.iter().position(|line| line == what).unwrap();
    assert!(at("pause") < at("start"), "{log:?}");
    assert!(!world.camera.sends());
}

#[test]
fn h264_that_leaves_the_channel_ends_a_camera_the_node_has_not_got_and_no_other() {
    use pylon_voice_signal::VideoCodec as C;
    let list = codecs(&[C::Vp8]);
    let mut world = World::live();
    world.with(|camera, cx| camera.set_codecs(Some(&list), cx));
    world.settle();
    assert_eq!(world.take_log(), NOTHING);
    assert!(world.is_live());

    let mut world = World::new();
    world.start();
    world.step();
    world.with(|camera, cx| camera.set_codecs(Some(&list), cx));
    world.settle();
    assert!(!world.log.iter().any(|line| line.contains("CreateSource")));
    assert_eq!(world.told.last(), Some(&OFF));
    world.assert_clean("without H264");
}

// ─── Stopped, and what else ends it, at every state ──────────────

/// Runs `end` after each number of answers a camera needs to be live, then hands over all there
/// is. With `one_layer` the node refuses two.
fn at_every_state(one_layer: bool, end: impl Fn(&mut World, usize)) {
    let begin = || {
        let mut world = World::new();
        if one_layer {
            world.server.refuses = [("CreateSource", ErrorCode::InvalidArgument)].into();
        }
        world.start();
        world
    };
    let mut whole = begin();
    let mut steps = 0;
    while whole.step() {
        steps += 1;
    }
    assert!(whole.is_live() && steps >= 6, "{steps} answers");
    for step in 0..=steps {
        let mut world = begin();
        for _ in 0..step {
            assert!(world.step());
        }
        end(&mut world, step);
        world.settle();
        world.assert_clean(&format!("ended after {step} answers"));
    }
}

#[test]
fn a_stop_at_every_state_leaves_no_transport_no_key_id_and_no_open_camera() {
    for one_layer in [false, true] {
        at_every_state(one_layer, |world, _| {
            world.take_told();
            world.stop();
            assert!(world.media.cameras.is_empty(), "closed at once");
            world.settle();
            assert_eq!(world.told, [OFF], "a stop says nothing else");
        });
    }
}

#[test]
fn a_stop_while_no_socket_carries_the_session_is_made_good_after_the_resume() {
    at_every_state(false, |world, _| {
        world.matcher.detach("cut");
        world.stop();
        assert!(world.media.cameras.is_empty(), "closed at once");
        assert!(!world.log.contains(&"CloseTransport".into()));
        world.matcher.resume().unwrap();
        world.tick();
    });
}

#[test]
fn a_session_that_ends_and_then_a_stop_leaves_nothing_at_every_state() {
    at_every_state(false, |world, _| {
        world.new_session();
        world.stop();
    });
    at_every_state(false, |world, _| {
        world.lose_session();
        world.stop();
        world.settle();
        world.matcher = ready_matcher();
        world.tick();
    });
}

#[test]
fn a_leave_leaves_nothing_at_every_state() {
    at_every_state(false, |world, step| {
        world.with(|camera, cx| camera.silence(cx));
        assert!(world.media.cameras.is_empty());
        let there = world.camera.run.as_ref().unwrap().transport.is_some();
        world.tick();
        assert!(world.media.cameras.is_empty(), "it does not open again");
        let ticket = world.with(|camera, cx| camera.shutdown(cx));
        assert_eq!(ticket.is_some(), there, "after {step} answers");
        world.start();
        assert!(world.camera.run.is_none(), "nothing starts while we leave");
    });
}

#[test]
fn a_move_to_another_channel_ends_it_at_every_state_and_says_nothing() {
    at_every_state(false, |world, _| {
        world.take_told();
        // The node closes the source, not the transport, and says so before it says we moved.
        let nodes: Vec<LocalId> = world.server.sources.keys().copied().collect();
        world.server.sources.clear();
        if !nodes.is_empty() {
            world.with(|camera, cx| camera.closed(&nodes, cx));
        }
        world.with(|camera, cx| camera.set_channel(&channel("11"), cx));
        world.settle();
        world.now += SECOND * 2;
        world.tick();
        assert_eq!(world.told, [OFF]);
    });
}

#[test]
fn a_move_closes_the_transport_alone() {
    let mut world = World::live();
    world.server.sources.clear();
    world.with(|camera, cx| camera.set_channel(&channel("11"), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        ["pause", "close camera", "close engine", "CloseTransport"]
    );
    world.assert_clean("after the move");
}

#[test]
fn a_stop_undoes_everything_in_order_and_is_off_once_the_engine_is_closed() {
    let mut world = World::live();
    world.stop();
    assert_eq!(
        world.take_log(),
        [
            "pause",
            "close camera",
            "close engine",
            "Close",
            "CloseTransport",
        ]
    );
    assert_eq!(world.keys.held.len(), 1, "until the engine is closed");
    assert_eq!(world.take_told(), []);
    assert!(world.camera.is_closing());
    world.settle();
    assert_eq!(world.take_told(), [OFF]);
    world.assert_clean("after the stop");
}

#[test]
fn an_engine_that_does_not_close_is_left_behind_after_two_seconds() {
    let mut world = World::live();
    world.media.closes = false;
    world.stop();
    world.settle();
    assert_eq!(world.take_told(), []);
    assert_eq!(world.next_deadline(), SECOND * 2);
    assert_eq!(world.take_told(), [OFF]);
    world.assert_clean("without the engine's word");
}

#[test]
fn a_transport_made_after_the_stop_is_given_back_and_a_new_camera_waits_for_that() {
    let mut world = World::new();
    world.start();
    world.step();
    world.stop();
    world.start();
    // The new camera is open before the old one's transport came.
    let device = world.inbox.pop_back().unwrap();
    world.inbox.push_front(device);
    world.step();
    let creates = |world: &World| {
        let all = world.log.iter().filter(|line| *line == "CreateTransport");
        all.count()
    };
    assert_eq!(creates(&world), 1);
    world.step();
    assert_eq!(world.log.last().unwrap(), "CloseTransport");
    assert_eq!(creates(&world), 1, "not before the old one is closed");
    world.settle();
    assert_eq!(creates(&world), 2);
    assert!(world.is_live());
    world.stop();
    world.settle();
    world.assert_clean("after both");
}

#[test]
fn a_source_the_server_closes_ends_the_camera_and_says_so_unless_we_moved() {
    let mut world = World::live();
    let nodes: Vec<LocalId> = world.server.sources.keys().copied().collect();
    world.server.sources.clear();
    world.with(|camera, cx| camera.closed(&[LocalId(9_999)], cx));
    assert!(world.is_live(), "another's node");
    world.with(|camera, cx| camera.closed(&nodes, cx));
    world.settle();
    assert_eq!(world.take_told(), [OFF]);
    assert_eq!(world.next_deadline(), SECOND);
    assert_eq!(world.take_told(), [ended("the server ended the camera")]);
    world.assert_clean("after the server's end");
}

// ─── Keys ────────────────────────────────────────────────────────

#[test]
fn a_new_key_is_set_and_without_one_nothing_is_sent() {
    let mut world = World::live();
    world.with(|camera, cx| camera.sending_key(Some(key(2)), cx));
    world.with(|camera, cx| camera.send_key_frame(cx));
    assert_eq!(world.take_log(), ["key 2", "key frame"]);
    world.with(|camera, cx| camera.sending_key(None, cx));
    assert_eq!(world.take_log(), ["pause"]);
    assert!(!world.camera.sends());
    world.settle();
    assert_eq!(world.media.cameras.len(), 1, "the camera stays open");
    world.with(|camera, cx| camera.sending_key(Some(key(3)), cx));
    assert_eq!(world.take_log(), ["key 3", "resume"]);
    world.with(|camera, cx| camera.media_ready(false, cx));
    world.with(|camera, cx| camera.media_ready(true, cx));
    assert_eq!(world.take_log(), ["pause", "resume"]);
    assert_eq!(world.take_told(), [], "the person paused nothing");
}

// ─── Paused ──────────────────────────────────────────────────────

#[test]
fn a_pause_closes_the_camera_and_a_resume_opens_it_on_the_same_stream() {
    let mut world = World::live();
    world.pause(true);
    assert_eq!(
        world.take_log(),
        ["pause", "close camera", "SetSourcePaused true"]
    );
    world.settle();
    assert_eq!(world.take_told(), [live(true, HD)]);
    assert!(!world.camera.sends());
    // The engine goes on reporting, without a picture.
    world.engine(Event::Stats(Stats::default()));
    assert_eq!(world.take_log(), NOTHING);
    assert_eq!(world.take_told(), []);

    world.pause(false);
    assert_eq!(
        world.take_log(),
        ["resume", "open default", "SetSourcePaused false"]
    );
    world.settle();
    assert_eq!(world.take_log(), ["replace source"]);
    assert_eq!(world.take_told(), [live(false, HD)]);
}

#[test]
fn a_resume_before_the_old_source_was_heard_to_end_goes_on() {
    let mut world = World::live();
    world.pause(true);
    let the_end = world.inbox.pop_back().unwrap();
    assert!(world.inbox.is_empty());
    world.pause(false);
    world.step();
    assert_eq!(world.log.last().unwrap(), "replace source");
    world.inbox.push_front(the_end);
    world.settle();
    assert!(world.is_live());
    assert_eq!(world.media.cameras.len(), 1);
    assert!(
        !world
            .told
            .iter()
            .any(|told| matches!(told, CameraEvent::Notice(_)))
    );
}

#[test]
fn a_camera_paused_before_its_first_picture_closes_with_it() {
    let mut world = World::new();
    world.start();
    world.step();
    world.pause(true);
    world.settle();
    assert_eq!(world.told, [STARTING, live(true, HD)]);
    assert!(world.media.cameras.is_empty());
    assert!(world.log.contains(&"SetSourcePaused true".into()));
    let pause = world.log.iter().position(|line| line == "pause").unwrap();
    let start = world.log.iter().position(|line| line == "start").unwrap();
    assert!(pause < start, "nothing of it is sent: {:?}", world.log);
}

#[test]
fn a_paused_camera_is_published_anew_without_being_opened() {
    let mut world = World::paused();
    world.new_session();
    world.settle();
    let log = world.take_log();
    assert_eq!(
        log,
        [
            "close engine",
            "CreateTransport",
            "engine H264 1100k to 1100k kid 2 key 1",
            "pause",
            "ConnectTransport",
            "CreateSource r0 r1",
            "SetSourcePaused true",
        ]
    );
    assert_eq!(world.take_told(), [STARTING, live(true, HD)]);
    world.pause(false);
    world.settle();
    assert_eq!(
        world.take_log(),
        ["resume", "open default", "SetSourcePaused false", "start"]
    );
    assert_eq!(world.take_told(), [live(false, HD)]);
}

#[test]
fn a_pause_just_after_it_was_published_anew_is_live_and_closed() {
    let mut world = World::live();
    world.new_session();
    while !world.log.contains(&"start".into()) {
        assert!(world.step());
    }
    world.pause(true);
    world.inbox.retain(|news| matches!(news, News::Node(_)));
    assert_eq!(world.told.last(), Some(&live(true, HD)));
    assert!(world.media.cameras.is_empty());
}

#[test]
fn a_camera_that_cannot_be_opened_after_a_pause_ends() {
    let mut world = World::paused();
    world.media.opens = [Some(DeviceNews::Ended("in use".into()))].into();
    world.pause(false);
    world.settle();
    assert_eq!(world.take_told(), [live(false, HD), ended("in use"), OFF]);
    world.assert_clean("after the resume");

    let mut world = World::paused();
    world.media.refuses_camera = Some("no camera".into());
    world.pause(false);
    world.settle();
    assert_eq!(world.take_told(), [ended("no camera"), OFF]);
    world.assert_clean("after the resume");
}

#[test]
fn a_stop_and_a_leave_while_paused_leave_nothing() {
    let mut world = World::paused();
    world.stop();
    world.settle();
    world.assert_clean("a stop");
    let mut world = World::paused();
    assert!(world.with(|camera, cx| camera.shutdown(cx)).is_some());
    world.settle();
    world.assert_clean("a leave");
}

// ─── The device ──────────────────────────────────────────────────

#[test]
fn a_camera_that_goes_ends_with_its_reason() {
    let mut world = World::live();
    world.camera_says(false, DeviceNews::Ended("unplugged".into()));
    world.settle();
    assert_eq!(world.take_told(), [ended("unplugged"), OFF]);
    world.assert_clean("unplugged");
}

#[test]
fn a_source_or_an_encoder_that_fails_ends_the_camera_with_its_message() {
    for event in [
        source_failed("the encoder failed"),
        Event::EncoderFailed {
            codec: VideoCodec::H264,
            message: "the encoder failed".into(),
        },
    ] {
        let mut world = World::live();
        world.engine(event);
        world.settle();
        assert_eq!(world.take_told(), [ended("the encoder failed"), OFF]);
        world.assert_clean("after the failure");
    }
}

#[test]
fn another_device_takes_over_once_it_gives_pictures() {
    let mut world = World::live();
    world.media.opens = [None].into();
    world.device("b");
    world.settle();
    assert_eq!(world.take_log(), ["open b"]);
    assert_eq!(world.media.cameras.len(), 2, "the old one goes on");
    world.camera_says(
        true,
        DeviceNews::Ready {
            width: 1280,
            height: 720,
        },
    );
    world.settle();
    assert_eq!(world.take_log(), ["replace source", "close camera"]);
    assert_eq!(world.take_told(), []);
    assert!(world.is_live());
    // What it is paused and opened again with.
    world.pause(true);
    world.pause(false);
    assert!(world.take_log().contains(&"open b".into()));
}

#[test]
fn another_device_that_does_not_open_leaves_the_old_one() {
    type Refusal<'a> = (&'a dyn Fn(&mut World), &'a str);
    let refusals: [Refusal<'_>; 3] = [
        (
            &|world| {
                world.media.opens = [Some(DeviceNews::Ended("in use".into()))].into();
                world.device("b");
            },
            "in use",
        ),
        (
            &|world| {
                world.media.refuses_camera = Some("no such camera".into());
                world.device("b");
            },
            "no such camera",
        ),
        (
            &|world| {
                world.media.opens = [None].into();
                world.device("b");
                for _ in 0..10 {
                    world.now += SECOND;
                    world.engine(Event::Stats(stats(HD)));
                }
                world.tick();
            },
            "the camera gives no picture",
        ),
    ];
    for (refuse, reason) in refusals {
        let mut world = World::live();
        refuse(&mut world);
        world.settle();
        assert!(!world.log.contains(&"replace source".into()));
        assert_eq!(world.take_told(), [unchanged(reason)]);
        assert_eq!(world.media.cameras.len(), 1);
        assert_eq!(
            world.camera.run.as_ref().unwrap().wants,
            CameraDevice::Default
        );
        // It stays what a resume opens.
        world.take_log();
        world.pause(true);
        world.pause(false);
        assert!(world.take_log().contains(&"open default".into()));
    }
    let mut world = World::live();
    world.device("synthetic");
    assert_eq!(world.take_log(), NOTHING);
    assert_eq!(
        world.take_told(),
        [unchanged("test sources are not allowed here")]
    );
    assert!(world.is_live());
}

#[test]
fn a_camera_that_goes_while_another_opens_is_replaced_and_ends_only_if_that_fails() {
    // Either may be heard of first.
    for source_first in [true, false] {
        for opens in [true, false] {
            let mut world = World::live();
            world.media.opens = [None].into();
            world.device("b");
            if source_first {
                world.engine(source_failed("the source ended"));
            }
            world.camera_says(false, DeviceNews::Ended("unplugged".into()));
            if !source_first {
                world.engine(source_failed("the source ended"));
            }
            assert_eq!(world.take_told(), []);
            assert!(world.is_live());
            let news = if opens {
                DeviceNews::Ready {
                    width: 1280,
                    height: 720,
                }
            } else {
                DeviceNews::Ended("in use".into())
            };
            world.camera_says(true, news);
            world.settle();
            if opens {
                assert_eq!(
                    world.take_log(),
                    ["open b", "replace source", "close camera"]
                );
                assert!(world.is_live());
            } else {
                assert!(matches!(
                    &world.take_told()[..],
                    [CameraEvent::Notice(_), OFF]
                ));
                world.assert_clean("neither camera");
            }
        }
    }
}

#[test]
fn another_device_chosen_before_the_first_opened_is_the_one_opened() {
    let mut world = World::new();
    world.media.opens = [None].into();
    world.device("a");
    world.start();
    world.now += SECOND * 4;
    world.device("b");
    assert_eq!(world.take_log(), ["open a", "close a", "open b"]);
    world.settle();
    assert!(world.is_live());
}

#[test]
fn another_device_chosen_while_paused_is_opened_by_the_resume() {
    let mut world = World::paused();
    world.device("b");
    assert_eq!(world.take_log(), NOTHING);
    world.pause(false);
    world.settle();
    assert!(world.take_log().contains(&"open b".into()));
    assert!(world.is_live());
}

#[test]
fn a_choice_taken_back_keeps_the_running_camera() {
    let mut world = World::live();
    world.media.opens = [None].into();
    world.device("b");
    world.with(|camera, cx| camera.set_device(None, cx));
    world.settle();
    assert_eq!(world.take_log(), ["open b", "close b"]);
    assert!(world.is_live());
}

#[test]
fn a_device_change_resolving_to_the_open_camera_keeps_it_without_replacing_the_source() {
    let mut world = World::live();
    let cur_id = world
        .camera
        .run
        .as_ref()
        .unwrap()
        .device
        .as_ref()
        .unwrap()
        .id;
    world.media.opens = [Some(DeviceNews::SameAs(cur_id))].into();
    world.device("a");
    world.settle();
    assert_eq!(world.take_log(), ["open a", "close a"]);
    assert_eq!(world.take_told(), []);
    assert_eq!(world.media.cameras.len(), 1);
    assert!(world.media.cameras.contains_key(&cur_id.0));
    assert!(world.is_live());

    // The open device now carries the new setting, so reverting to it short-circuits.
    world.media.opens = [None].into();
    world.device("b");
    world.device("a");
    world.settle();
    assert_eq!(world.take_log(), ["open b", "close b"]);
    assert!(world.media.cameras.contains_key(&cur_id.0));

    // Switching back to Default when it resolves to the same open camera also keeps it.
    world.media.opens = [Some(DeviceNews::SameAs(cur_id))].into();
    world.with(|camera, cx| camera.set_device(None, cx));
    world.settle();
    assert_eq!(world.take_log(), ["open default", "close camera"]);
    assert_eq!(world.take_told(), []);
    assert_eq!(world.media.cameras.len(), 1);
    assert!(world.media.cameras.contains_key(&cur_id.0));
    assert!(world.is_live());

    world.stop();
    world.settle();
    world.assert_clean("after keeping same device");
}

#[test]
fn a_running_camera_that_fails_while_a_same_device_change_is_in_flight_ends_with_its_reason() {
    let mut world = World::live();
    let cur_id = world
        .camera
        .run
        .as_ref()
        .unwrap()
        .device
        .as_ref()
        .unwrap()
        .id;
    world.media.opens = [None].into();
    world.device("a");
    world.camera_says(false, DeviceNews::Ended("unplugged".into()));
    assert_eq!(world.take_told(), []);
    world.camera_says(true, DeviceNews::SameAs(cur_id));
    world.settle();
    assert_eq!(world.take_told(), [ended("unplugged"), OFF]);
    world.assert_clean("after broken same-device change");
}

#[test]
fn a_current_device_still_opening_that_matches_a_newer_choice_hands_over_to_it() {
    let mut world = World::paused();
    world.media.opens = [None, None].into();
    world.pause(false);
    world.device("a");
    let next_id = world.camera.run.as_ref().unwrap().next.as_ref().unwrap().id;
    world.camera_says(false, DeviceNews::SameAs(next_id));
    world.camera_says(
        false,
        DeviceNews::Ready {
            width: 1280,
            height: 720,
        },
    );
    world.settle();
    assert!(world.is_live());
    assert_eq!(world.media.cameras.len(), 1);
    assert!(world.media.cameras.contains_key(&next_id.0));
    assert_eq!(world.take_told(), [live(false, HD)]);
    world.stop();
    world.settle();
    world.assert_clean("after opening handover");
}

#[test]
fn a_small_device_after_a_large_one_leaves_the_large_layer_alone() {
    let mut world = World::live();
    world.media.size = (320, 240);
    world.device("b");
    world.settle();
    assert_eq!(
        world.take_log(),
        ["open b", "replace source", "one layer", "close camera"]
    );
    assert!(world.camera.one_layer());
}

#[test]
fn a_failure_told_around_a_replacement_is_not_taken_for_the_new_sources() {
    let mut world = World::live();
    world.media.opens = [None].into();
    world.device("b");
    world.camera_says(
        true,
        DeviceNews::Ready {
            width: 1280,
            height: 720,
        },
    );
    world.take_log();
    // The old camera's source, heard of late.
    world.engine(source_failed("the source ended"));
    assert_eq!(world.take_log(), ["replace source"]);
    assert_eq!(world.take_told(), []);
    world.engine(source_failed("the encoder failed"));
    world.settle();
    assert_eq!(world.take_told(), [ended("the encoder failed"), OFF]);
    world.assert_clean("after the second");
}

// ─── The path, and publishing anew ───────────────────────────────

#[test]
fn a_dead_path_is_restarted_and_the_camera_goes_on() {
    let mut world = World::live();
    world.engine(Event::IceState(IceState::Disconnected));
    assert!(matches!(world.camera.flow(), Flow::Dead(_)));
    assert!(world.camera.sends(), "it keeps its part of the uplink");
    world.settle();
    assert_eq!(world.take_log(), ["RestartIce", "restart ice \"p\""]);
    world.engine(Event::Call(CallNews::IceRestart(
        IceRestartOutcome::Connected,
    )));
    assert_eq!(world.camera.flow(), Flow::Flowing);
    assert_eq!(world.take_told(), []);
}

fn anew(kid: u32) -> Vec<String> {
    [
        "pause",
        "close engine",
        "Close",
        "CloseTransport",
        "CreateTransport",
        &format!("engine H264 1100k to 1100k kid {kid} key 1"),
        "ConnectTransport",
        "CreateSource r0 r1",
        "start",
    ]
    .map(String::from)
    .to_vec()
}

/// The path is lost: no restart brings back an address that is gone.
fn lose_path(world: &mut World) {
    world.engine(Event::Call(CallNews::RouteLost(RouteLost {
        error: "no route".into(),
        address_gone: true,
    })));
    world.settle();
}

#[test]
fn a_path_lost_for_good_is_another_transport_twice_in_a_minute_and_then_the_end() {
    let mut world = World::live();
    lose_path(&mut world);
    assert_eq!(world.take_log(), anew(2), "the camera stays open");
    assert_eq!(world.take_told(), [STARTING, live(false, HD)]);
    lose_path(&mut world);
    assert_eq!(world.take_log(), anew(3));
    world.take_told();
    lose_path(&mut world);
    assert_eq!(
        world.take_told(),
        [ended("the camera's path is lost (address_gone)"), OFF]
    );
    world.assert_clean("after the third loss");
}

#[test]
fn a_minute_after_it_was_published_anew_that_is_forgotten() {
    let mut world = World::live();
    for _ in 0..4 {
        lose_path(&mut world);
        world.forget();
        for _ in 0..31 {
            world.now += SECOND;
            world.engine(Event::Stats(stats(HD)));
        }
    }
}

#[test]
fn an_engine_that_says_nothing_for_five_seconds_or_stops_is_replaced() {
    let mut world = World::live();
    assert_eq!(world.next_deadline(), SECOND * 5);
    world.settle();
    assert_eq!(world.take_log(), anew(2));
    world.engine(Event::Error {
        message: "gone".into(),
        fatal: true,
    });
    world.engine(Event::Closed(CloseReason::Error));
    world.settle();
    assert_eq!(world.take_log(), anew(3));
    world.take_told();
    let sender = world.camera.sender().unwrap();
    world.with(|camera, cx| camera.input(CameraInput::EngineLost(sender), cx));
    world.settle();
    assert_eq!(
        world.take_told(),
        [ended("the camera's transport stopped"), OFF]
    );
    world.assert_clean("after the third");
}

#[test]
fn a_new_voice_session_publishes_the_same_open_camera() {
    let mut world = World::live();
    world.lose_session();
    assert_eq!(world.take_log(), ["pause", "close engine"]);
    assert_eq!(world.media.cameras.len(), 1, "the light stays on");
    world.enter_session();
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "CreateTransport",
            "engine H264 1100k to 1100k kid 2 key 1",
            "ConnectTransport",
            "CreateSource r0 r1",
            "start",
        ]
    );
    assert_eq!(world.take_told(), [STARTING, live(false, HD)]);
}

#[test]
fn a_resumed_session_leaves_the_camera_alone_and_gets_what_waited() {
    let mut world = World::live();
    world.matcher.detach("cut");
    world.pause(true);
    assert!(world.media.cameras.is_empty(), "closed all the same");
    world.settle();
    world.take_log();
    world.matcher.resume().unwrap();
    world.tick();
    world.settle();
    assert_eq!(world.take_log(), ["SetSourcePaused true"]);
    assert!(world.is_live());
}

#[test]
fn a_path_is_checked_at_once_when_the_network_comes_back() {
    let mut world = World::live();
    assert!(world.with(|camera, cx| camera.restart_path(cx)));
    assert_eq!(world.take_log(), ["RestartIce"]);
    assert!(!World::new().with(|camera, cx| camera.restart_path(cx)));
}

// ─── What it says and is told besides ────────────────────────────

#[test]
fn the_previews_sink_is_said_with_the_state() {
    let mut world = World::live();
    let sink = SinkId(1 << 32);
    world.with(|camera, _| camera.set_preview(Some(sink)));
    assert!(matches!(
        world.take_told()[..],
        [CameraEvent::State(ShareState::Live { preview: Some(shown), .. })] if shown == sink
    ));
}

#[test]
fn news_of_what_was_let_go_of_and_answers_of_others_are_left_alone() {
    let mut world = World::live();
    let sender = world.camera.sender().unwrap();
    let device = world
        .camera
        .run
        .as_ref()
        .unwrap()
        .device
        .as_ref()
        .unwrap()
        .id;
    let settled = Settled {
        ticket: world.matcher.sync().unwrap(),
        request: "Sync",
        outcome: Outcome::Done,
    };
    assert!(!world.with(|camera, cx| camera.settled(&settled, cx)));
    world.settle();
    world.stop();
    world.start();
    world.settle();
    world.forget();
    let closed = Box::new(Event::Closed(CloseReason::Requested));
    for input in [
        CameraInput::Engine(sender, closed),
        CameraInput::EngineLost(sender),
        CameraInput::Device(device, DeviceNews::Ended("unplugged".into())),
    ] {
        world.with(|camera, cx| camera.input(input, cx));
    }
    assert_eq!(world.take_log(), NOTHING);
    assert_eq!(world.take_told(), []);
}

/// What the session tells the uplink of a camera.
fn sending(camera: &Camera) -> Sending {
    Sending {
        camera: camera
            .sender()
            .filter(|_| camera.sends())
            .map(|sender| SendingCamera {
                sender,
                one_layer: camera.one_layer(),
            }),
        ..Sending::default()
    }
}

#[test]
fn the_uplinks_caps_reach_the_engine_when_it_starts_and_again_after_a_pause() {
    let mut world = World::new();
    let mut uplink = Uplink::default();
    let mut divide = |world: &mut World| {
        uplink.set_sending(sending(&world.camera), world.now);
        if let Some(caps) = uplink.tick(world.now).camera {
            world.with(|camera, cx| camera.set_caps(caps, cx));
        }
        let caps = world.log.iter().filter(|line| line.starts_with("caps"));
        let caps = caps.cloned().collect::<Vec<_>>();
        world.log.clear();
        caps
    };
    world.start();
    assert_eq!(divide(&mut world), NOTHING);
    world.settle();
    let first = ["caps 300000 Some(800000) seek 0"];
    assert_eq!(divide(&mut world), first);
    world.now += SECOND;
    assert_eq!(divide(&mut world), NOTHING, "told once");
    world.pause(true);
    world.settle();
    assert_eq!(divide(&mut world), NOTHING);
    world.pause(false);
    world.settle();
    assert_eq!(divide(&mut world), first);
}

// ─── Any order ───────────────────────────────────────────────────

/// Numbers that are the same at every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        // xorshift64
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// Hands over the oldest answer of the node or of the media: only among each other are they in
/// order.
fn random_step(world: &mut World, dice: &mut Dice) {
    let node = dice.roll(2) == 0;
    // The voice socket hands over nothing while it is down.
    if node && world.matcher.is_detached() {
        return;
    }
    let of = |news: &News| matches!(news, News::Node(_)) == node;
    if let Some(news) = world
        .inbox
        .iter()
        .position(of)
        .and_then(|at| world.inbox.remove(at))
    {
        world.inbox.push_front(news);
        world.step();
    }
}

fn random_turn(world: &mut World, dice: &mut Dice) {
    use pylon_voice_signal::VideoCodec as C;
    let sending = world.camera.sender().is_some();
    let open = world
        .camera
        .run
        .as_ref()
        .is_some_and(|run| run.device.is_some());
    match dice.roll(18) {
        0 | 1 => world.start(),
        2 => world.stop(),
        3 | 4 => {
            let paused = dice.roll(2) == 0;
            world.pause(paused);
        }
        5 => {
            let device = [None, Some("a"), Some("b")][dice.roll(3) as usize];
            world.with(|camera, cx| camera.set_device(device.map(String::from), cx));
        }
        6 if sending => world.engine(source_failed("failed")),
        7 if open => world.camera_says(false, DeviceNews::Ended("unplugged".into())),
        8 if sending => world.engine(Event::Closed(CloseReason::Error)),
        9 => {
            let list = codecs([&[C::H264][..], &[C::Vp8]][dice.roll(2) as usize]);
            world.with(|camera, cx| camera.set_codecs(Some(&list), cx));
        }
        10 => {
            let epoch = (dice.roll(3) > 0).then_some(2);
            world.keys.epoch = epoch;
            world.with(|camera, cx| camera.sending_key(epoch.map(key), cx));
        }
        11 => world.new_session(),
        12 if !world.matcher.is_detached() => world.matcher.detach("cut"),
        12 | 13 if world.matcher.is_detached() => {
            world.matcher.resume().unwrap();
            world.tick();
        }
        14 if sending => world.engine(Event::IceState(IceState::Disconnected)),
        15 => {
            let news = [None, Some(DeviceNews::Ended("in use".into()))];
            world.media.opens = [news[dice.roll(2) as usize].clone()].into();
            world.media.size = [HD, (320, 240)][dice.roll(2) as usize];
        }
        16 => {
            let refusals = [
                ("CreateSource", ErrorCode::InvalidArgument),
                ("CreateSource", ErrorCode::Internal),
                ("CreateTransport", ErrorCode::Internal),
                ("RestartIce", ErrorCode::InvalidState),
            ];
            world.server.refuses = [refusals[dice.roll(4) as usize]].into();
        }
        17 => {
            world.now += Duration::from_millis(dice.roll(4_000));
            world.tick();
        }
        _ => random_step(world, dice),
    }
}

/// Everything a turn may have broken works again.
fn mend(world: &mut World) {
    world.server.refuses.clear();
    world.media.opens.clear();
    if world.matcher.is_detached() {
        world.matcher.resume().unwrap();
    }
    world.tick();
}

#[test]
fn whatever_happens_in_whatever_order_a_stop_leaves_nothing() {
    let mut lived = 0;
    for seed in 1..=3_000 {
        let mut dice = Dice(u64::wrapping_mul(seed, 0x9e37_79b9_7f4a_7c15));
        let mut world = World::new();
        world.start();
        for _ in 0..dice.roll(60) {
            random_turn(&mut world, &mut dice);
            for _ in 0..dice.roll(4) {
                random_step(&mut world, &mut dice);
            }
            lived += u32::from(world.is_live());
            let paused = matches!(world.camera.shown, ShareState::Live { paused: true, .. });
            assert!(
                !paused || world.media.cameras.is_empty(),
                "seed {seed}: the light is on while paused: {:?}",
                world.log
            );
        }
        world.stop();
        mend(&mut world);
        world.settle();
        world.now += SECOND * 2;
        world.tick();
        world.settle();
        world.assert_clean(&format!("seed {seed}"));
    }
    assert!(lived > 1_000, "hardly a camera was live: {lived}");
}

#[test]
fn whatever_happened_a_camera_with_everything_working_again_is_live_or_said_to_be_over() {
    let mut lives = 0;
    for seed in 1..=3_000 {
        let mut dice = Dice(u64::wrapping_mul(seed, 0xd1b5_4a32_d192_ed03));
        let mut world = World::new();
        world.start();
        for _ in 0..dice.roll(40) {
            random_turn(&mut world, &mut dice);
        }
        world.keys.epoch = Some(3);
        mend(&mut world);
        world.with(|camera, cx| camera.set_codecs(None, cx));
        world.with(|camera, cx| camera.sending_key(Some(key(3)), cx));
        world.pause(false);
        for _ in 0..12 {
            world.settle();
            world.now += SECOND;
            if world.camera.sender().is_some() {
                // The engine reports what its source makes, and one without a source nothing.
                let sender = world.camera.sender().unwrap();
                let report = match world.media.engines[&sender.0] {
                    Some(_) => stats(world.media.size),
                    None => Stats::default(),
                };
                world.engine(Event::Stats(report));
            }
            let restarting = world
                .camera
                .run
                .as_ref()
                .is_some_and(|run| run.path.dead_since().is_some());
            if restarting && world.camera.sender().is_some() {
                let outcome = IceRestartOutcome::Connected;
                world.engine(Event::Call(CallNews::IceRestart(outcome)));
            }
            world.tick();
        }
        world.settle();
        let told = &world.camera.shown;
        if world.camera.run.is_some() {
            lives += 1;
            assert!(
                matches!(told, ShareState::Live { paused: false, .. })
                    && world.media.cameras.len() == 1,
                "seed {seed}: {:#?} {:?}",
                world.camera,
                world.log
            );
        } else {
            assert_eq!(*told, ShareState::Off, "seed {seed}");
        }
    }
    assert!(lives > 500, "hardly a camera was left: {lives}");
}

#[test]
fn a_camera_that_gives_no_picture_does_not_take_the_one_chosen_in_its_place_with_it() {
    let mut world = World::paused();
    // Resuming opens a device that never reports ready.
    world.media.opens = [None, None].into();
    world.pause(false);
    world.settle();
    let pass = |world: &mut World, seconds| {
        for _ in 0..seconds {
            world.now += SECOND;
            world.engine(Event::Stats(Stats::default()));
            if world.camera.deadline().is_some_and(|at| world.now >= at) {
                world.tick();
            }
        }
    };
    // After 7 s the user picks another camera, which needs 4 s to open.
    pass(&mut world, 7);
    world.device("b");
    pass(&mut world, 3);
    assert!(
        world.camera.run.is_some(),
        "ended 3 s after replacement camera b was chosen, before its 10 s open limit"
    );
    pass(&mut world, 1);
    world.camera_says(
        true,
        DeviceNews::Ready {
            width: 1280,
            height: 720,
        },
    );
    world.settle();
    assert!(world.is_live());
    assert!(world.log.contains(&"replace source".into()));

    // If neither camera ever answers, the camera still ends when the replacement's limit elapses.
    let mut world = World::paused();
    world.media.opens = [None, None].into();
    world.pause(false);
    world.settle();
    pass(&mut world, 7);
    world.device("b");
    pass(&mut world, 9);
    assert!(world.camera.run.is_some());
    pass(&mut world, 1);
    world.settle();
    assert!(world.camera.run.is_none());
    world.assert_clean("neither camera");
}
