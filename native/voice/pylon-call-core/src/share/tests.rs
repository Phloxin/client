// The share against a scripted node, event server, capture and engine: each does what the real one
// does with a request, as far as the share can tell, and its answers wait in one queue until a
// test hands them over. Time is a number the tests move.
//
// The log has what the share did, in order within each of `media`, `node` and `events`; what one
// entry did on several of them is logged in that order, since they are separate queues.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use pylon_call_api::{Optimize, ShareSound};
use pylon_media::{
    CloseReason, Degrade, FrameSink, IceRestartOutcome, IceState, Opened, Source, SourceControl,
    audio::AudioSource,
};
use pylon_voice_e2ee::{EngineKey, KEY_LEN};
use pylon_voice_signal::StreamKey;

use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    live::{Capture, LiveShareMedia, News as CaptureTold, System, this_machine},
    *,
};

/// The share with its real captures, sources and engines.
#[path = "live_tests.rs"]
mod live_tests;

const SECOND: Duration = Duration::from_secs(1);

/// The real media side for the tests of a whole call: it shares test patterns and encodes on the
/// CPU, and no GPU is asked. With `stuck`, a source that is to end does not until that is set.
pub(crate) fn on_the_cpu(
    stuck: Option<Arc<AtomicBool>>,
) -> (LiveShareMedia, UnboundedReceiver<ShareInput>) {
    LiveShareMedia::with(Arc::new(OnTheCpu {
        machine: this_machine(),
        stuck,
    }))
}

struct OnTheCpu {
    machine: Arc<dyn System>,
    stuck: Option<Arc<AtomicBool>>,
}

impl System for OnTheCpu {
    fn codecs(&self, choice: EncoderChoice) -> Vec<VideoCodec> {
        match choice {
            EncoderChoice::Hardware => Vec::new(),
            EncoderChoice::Software => self.machine.codecs(choice),
        }
    }

    fn capture(&self, spec: &CaptureSpec, news: CaptureTold) -> Result<Arc<dyn Capture>, String> {
        if !matches!(spec.target, CaptureTarget::Pattern { .. }) {
            return Err("a test captures nothing real".into());
        }
        Ok(Arc::new(MayHang {
            real: self.machine.capture(spec, news)?,
            stuck: self.stuck.clone(),
        }))
    }

    fn sound(&self, sound: &SoundMode) -> Box<dyn AudioSource> {
        self.machine.sound(sound)
    }
}

/// A capture, or a source of one, that may not come back when it is to end.
struct MayHang<T> {
    real: T,
    stuck: Option<Arc<AtomicBool>>,
}

impl Capture for MayHang<Arc<dyn Capture>> {
    fn stop(&self) {
        self.real.stop();
    }

    fn source(&self, plan: &SourcePlan) -> Result<Box<dyn Source>, String> {
        Ok(Box::new(MayHang {
            real: self.real.source(plan)?,
            stuck: self.stuck.clone(),
        }))
    }
}

impl Source for MayHang<Box<dyn Source>> {
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        self.real.run(sink, control);
        while let Some(stuck) = &self.stuck
            && !stuck.load(Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn set_degrade(&mut self, degrade: Degrade) {
        self.real.set_degrade(degrade);
    }
}

enum News {
    Node(ServerMessage),
    Event(EventFrame),
    Media(ShareInput),
}

/// The captures, sources and engines.
struct FakeMedia {
    log: Vec<String>,
    answers: Vec<ShareInput>,
    captures: BTreeSet<u64>,
    sources: BTreeMap<u64, SourcePlan>,
    /// Each open engine's sound, and whether its source sends.
    engines: BTreeMap<u64, bool>,
    hardware: Vec<VideoCodec>,
    software: Vec<VideoCodec>,
    /// Whether an opened capture runs at once.
    captures_run: bool,
    /// Why the next builds fail.
    builds_fail: VecDeque<String>,
    /// Whether no build is ever done.
    builds_hang: bool,
    opens_fail: Option<String>,
    audio_error: Option<String>,
    /// Whether engines close when told to.
    closes: bool,
    /// The cap, the limit and whether it was alone, as an engine was told last.
    capped: Option<(u64, u64, bool)>,
    rtp: u32,
}

impl Default for FakeMedia {
    fn default() -> Self {
        Self {
            log: Vec::new(),
            answers: Vec::new(),
            captures: BTreeSet::new(),
            sources: BTreeMap::new(),
            engines: BTreeMap::new(),
            hardware: vec![VideoCodec::H264, VideoCodec::H264High],
            software: vec![VideoCodec::H264High, VideoCodec::H264],
            captures_run: true,
            builds_fail: VecDeque::new(),
            builds_hang: false,
            opens_fail: None,
            audio_error: None,
            closes: true,
            capped: None,
            rtp: 0,
        }
    }
}

fn choice_name(choice: EncoderChoice) -> &'static str {
    match choice {
        EncoderChoice::Hardware => "hw",
        EncoderChoice::Software => "sw",
    }
}

fn stats(codec: VideoCodec, hardware: bool) -> Stats {
    Stats {
        codec: codec.name(),
        encoded_width: Some(1920),
        encoded_height: Some(1080),
        hardware: Some(hardware),
        ..Stats::default()
    }
}

impl FakeMedia {
    fn say(&mut self, line: String) {
        self.log.push(line);
    }

    fn rtp(&mut self, kind: &str) -> Value {
        self.rtp += 1;
        json!({ "of": format!("{kind}#{}", self.rtp) })
    }

    fn known(&self, id: SenderId) -> Result<(), String> {
        self.engines
            .contains_key(&id.0)
            .then_some(())
            .ok_or_else(|| "the engine has stopped".into())
    }

    /// A source handed to an engine is the engine's.
    fn take(&mut self, id: SenderId, source: SourceId) -> Result<SourcePlan, String> {
        self.known(id)?;
        self.sources
            .remove(&source.0)
            .ok_or_else(|| "no such source".into())
    }
}

/// The media side a `World` runs with.
trait WorldMedia {
    fn share(&mut self) -> &mut dyn ShareMedia;
    /// What was asked of it since the last time.
    fn take_log(&mut self) -> Vec<String>;
    /// What it told since the last time.
    fn take_answers(&mut self) -> Vec<ShareInput>;
    /// What of a share is still there.
    fn left(&self) -> Option<&'static str>;
}

impl WorldMedia for FakeMedia {
    fn share(&mut self) -> &mut dyn ShareMedia {
        self
    }

    fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn take_answers(&mut self) -> Vec<ShareInput> {
        std::mem::take(&mut self.answers)
    }

    fn left(&self) -> Option<&'static str> {
        [
            (!self.captures.is_empty()).then_some("a capture"),
            (!self.sources.is_empty()).then_some("a source"),
            (!self.engines.is_empty()).then_some("an engine"),
        ]
        .into_iter()
        .flatten()
        .next()
    }
}

impl ShareMedia for FakeMedia {
    fn codecs(&self, choice: EncoderChoice) -> Vec<VideoCodec> {
        match choice {
            EncoderChoice::Hardware => self.hardware.clone(),
            EncoderChoice::Software => self.software.clone(),
        }
    }

    fn open_capture(&mut self, id: CaptureId, spec: &CaptureSpec) -> Result<(), String> {
        let target = match &spec.target {
            CaptureTarget::Desktop => "desktop".into(),
            CaptureTarget::Window { handle, .. } => format!("window {handle}"),
            other => format!("{other:?}"),
        };
        let token = spec.restore_token.as_deref().unwrap_or("none");
        let encoder = match spec.choice {
            EncoderChoice::Hardware => "",
            EncoderChoice::Software => " for sw",
        };
        self.say(format!(
            "capture {target} at {} token {token}{encoder}",
            spec.max_fps
        ));
        self.captures.insert(id.0);
        if self.captures_run {
            self.answers.push(ready(id, "t"));
        }
        Ok(())
    }

    fn drop_capture(&mut self, id: CaptureId) {
        assert!(self.captures.remove(&id.0), "capture {id:?} dropped twice");
        self.say("drop capture".into());
    }

    fn build_source(&mut self, id: SourceId, plan: &SourcePlan) {
        self.say(format!(
            "build {} {}x{}@{} {}",
            plan.codec.name(),
            plan.max_width,
            plan.max_height,
            plan.fps,
            choice_name(plan.choice)
        ));
        if self.builds_hang {
            self.sources.insert(id.0, plan.clone());
            return;
        }
        let built = match self.builds_fail.pop_front() {
            Some(reason) => Err(reason),
            None => {
                self.sources.insert(id.0, plan.clone());
                Ok(())
            }
        };
        self.answers.push(ShareInput::Source(id, built));
    }

    fn drop_source(&mut self, id: SourceId) {
        self.sources.remove(&id.0);
        self.say("drop source".into());
    }

    fn open_engine(&mut self, id: SenderId, params: OpenParams) -> Result<Opened, String> {
        if let Some(reason) = self.opens_fail.take() {
            return Err(reason);
        }
        let e2ee = params.e2ee.expect("a share is sealed");
        assert_eq!(e2ee.source.tag, 3);
        self.say(format!(
            "engine {} {}k to {}k kid {} key {} for {}{}",
            params.video.codec.name(),
            params.video.start_bitrate / 1000,
            params.video.max_bitrate / 1000,
            e2ee.kid,
            e2ee.epoch,
            e2ee.source.stream_key.as_deref().unwrap_or("nothing"),
            if params.audio.is_some() {
                " with sound"
            } else {
                ""
            },
        ));
        self.engines.insert(id.0, false);
        self.answers
            .push(ShareInput::Engine(id, Box::new(Event::Connected)));
        let audio_error = params.audio.and_then(|_| self.audio_error.take());
        let sound = params.audio.is_some() && audio_error.is_none();
        Ok(Opened {
            dtls_parameters: json!({ "role": "client" }),
            rtp_parameters: self.rtp("picture"),
            audio_rtp_parameters: sound.then(|| self.rtp("sound")),
            audio_error,
        })
    }

    fn start(&mut self, id: SenderId, source: SourceId) -> Result<(), String> {
        let plan = self.take(id, source)?;
        self.say(format!("start {}", choice_name(plan.choice)));
        self.answers.push(ShareInput::Engine(
            id,
            Box::new(Event::Stats(stats(
                plan.codec,
                plan.choice == EncoderChoice::Hardware,
            ))),
        ));
        Ok(())
    }

    fn replace_source(&mut self, id: SenderId, source: SourceId) -> Result<(), String> {
        let plan = self.take(id, source)?;
        self.say(format!("replace source {}", choice_name(plan.choice)));
        Ok(())
    }

    fn set_codec(&mut self, id: SenderId, codec: VideoCodec) -> Result<Value, String> {
        self.known(id)?;
        self.say(format!("set codec {}", codec.name()));
        Ok(self.rtp("picture"))
    }

    fn start_stream(&mut self, id: SenderId) -> Result<(), String> {
        self.known(id)?;
        self.say("start stream".into());
        Ok(())
    }

    fn set_key(&mut self, id: SenderId, key: &SendingKey) -> Result<(), String> {
        self.known(id)?;
        self.say(format!("key {}", key.epoch));
        Ok(())
    }

    fn set_cap(
        &mut self,
        id: SenderId,
        bps: u64,
        limit_bps: u64,
        alone: bool,
    ) -> Result<(), String> {
        self.known(id)?;
        self.capped = Some((bps, limit_bps, alone));
        self.say(format!("cap {bps}"));
        Ok(())
    }

    fn set_paused(&mut self, id: SenderId, paused: bool) -> Result<(), String> {
        self.known(id)?;
        self.say(if paused { "pause" } else { "resume" }.into());
        Ok(())
    }

    fn request_key_frame(&mut self, id: SenderId) -> Result<(), String> {
        self.known(id)?;
        self.say("key frame".into());
        Ok(())
    }

    fn restart_ice(&mut self, id: SenderId, ice_parameters: &Value) -> Result<(), String> {
        self.known(id)?;
        self.say(format!("restart ice {}", ice_parameters["password"]));
        Ok(())
    }

    fn add_audio(&mut self, id: SenderId, _params: AudioParams) -> Result<Value, String> {
        self.known(id)?;
        self.say("add audio".into());
        match self.audio_error.take() {
            Some(error) => Err(error),
            None => Ok(self.rtp("sound")),
        }
    }

    fn start_audio(&mut self, id: SenderId, sound: &SoundMode) -> Result<(), String> {
        self.known(id)?;
        self.engines.insert(id.0, true);
        self.say(format!("start audio {sound:?}"));
        Ok(())
    }

    fn end_audio(&mut self, id: SenderId) -> Result<(), String> {
        self.known(id)?;
        self.engines.insert(id.0, false);
        self.say("end audio".into());
        Ok(())
    }

    fn close_engine(&mut self, id: SenderId) {
        assert!(
            self.engines.remove(&id.0).is_some(),
            "engine {id:?} closed twice"
        );
        self.say("close engine".into());
        if self.closes {
            self.answers.push(ShareInput::EngineClosed(id));
        }
    }
}

fn ready(id: CaptureId, token: &str) -> ShareInput {
    let news = CaptureNews::Ready {
        width: 2560,
        height: 1440,
        restore_token: Some(token.into()),
    };
    ShareInput::Capture(id, news)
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

/// The node and the backend's streams, as both keep them.
#[derive(Default)]
struct Server {
    /// Each lease, and whether a source of it has been on the node.
    streams: BTreeMap<String, bool>,
    granted: u32,
    transports: BTreeSet<LocalId>,
    sources: BTreeMap<LocalId, (SourceType, String, LocalId)>,
    /// The parameters of each transport it makes.
    transport: Value,
    /// Hears the DTLS parameters a transport is connected with.
    connects: Option<Connects>,
    /// The requests refused the next time they come, by name, with the code.
    refuses: VecDeque<(&'static str, ErrorCode)>,
    /// How many op 8 are refused as `already_streaming` whatever there is.
    already_streaming: u32,
}

fn message(value: Value) -> ServerMessage {
    serde_json::from_value(value).unwrap()
}

impl Server {
    fn drop_source(&mut self, node: LocalId) {
        if let Some((_, key, _)) = self.sources.remove(&node)
            && !self.sources.values().any(|(_, other, _)| *other == key)
        {
            self.streams.remove(&key);
        }
    }

    /// Handles a request of the voice socket: its line for the log, and what comes back.
    fn node(&mut self, request: &Request) -> (String, Vec<ServerMessage>) {
        let refused = self
            .refuses
            .front()
            .is_some_and(|(name, _)| *name == request.name());
        let code = refused.then(|| self.refuses.pop_front().unwrap().1);
        let error = |object: Value, code: ErrorCode| {
            message(json!({ "Error": { "object": object, "code": code, "message": "refused" } }))
        };
        match request {
            Request::CreateTransport { new_transport, .. } => {
                let id = *new_transport;
                let line = "CreateTransport".to_string();
                if let Some(code) = code {
                    return (line, vec![error(json!({ "Transport": id }), code)]);
                }
                self.transports.insert(id);
                assert_eq!(self.transports.len(), 1, "a share has one transport");
                let answer =
                    json!({ "Transport": { "transport": id, "parameters": self.transport } });
                (line, vec![message(answer)])
            }
            Request::ConnectTransport {
                transport,
                transport_parameters,
            } => {
                let line = "ConnectTransport".to_string();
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
                let line = "RestartIce".to_string();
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
                    .iter()
                    .filter(|(_, (_, _, on))| on == transport)
                    .map(|(node, _)| *node)
                    .collect();
                for node in &nodes {
                    self.drop_source(*node);
                }
                let mut answers = Vec::new();
                if !nodes.is_empty() {
                    answers.push(message(json!({ "Closed": { "nodes": nodes } })));
                }
                answers.push(message(
                    json!({ "TransportClosed": { "transport": transport } }),
                ));
                ("CloseTransport".into(), answers)
            }
            Request::CreateSource {
                new_node,
                transport,
                kind,
                rtp_parameters,
                replaces,
                stream_key,
            } => {
                let old = match replaces {
                    Some(old) => format!(" for {}", self.name(*old)),
                    None => String::new(),
                };
                let key = stream_key.as_ref().map_or("", StreamKey::as_str);
                let of = rtp_parameters["of"].as_str().unwrap_or("nothing");
                let line = format!("CreateSource {kind:?} {of} in {key}{old}");
                if let Some(code) = code {
                    return (line, vec![error(json!({ "Source": new_node }), code)]);
                }
                let taken = self
                    .sources
                    .values()
                    .any(|(other, _, _)| other == kind && replaces.is_none());
                if taken || !self.streams.contains_key(key) || !self.transports.contains(transport)
                {
                    let denied = error(json!({ "Source": new_node }), ErrorCode::Denied);
                    return (line, vec![denied]);
                }
                self.streams.insert(key.into(), true);
                self.sources
                    .insert(*new_node, (*kind, key.into(), *transport));
                let mut answers = Vec::new();
                if let Some(old) = replaces {
                    self.drop_source(*old);
                    answers.push(message(json!({ "Closed": { "nodes": [old] } })));
                }
                let kind = match kind {
                    SourceType::Stream => {
                        json!({ "type": kind, "attr": { "codec": "H264", "stream_key": key } })
                    }
                    _ => json!({ "type": kind, "attr": { "stream_key": key } }),
                };
                let answer = json!({ "Source": { "node": new_node, "kind": kind } });
                answers.push(message(answer));
                (line, answers)
            }
            Request::SetSourcePaused { node, paused } => (
                format!("SetSourcePaused {} {paused}", self.name(*node)),
                vec![],
            ),
            Request::Close { node } => {
                let line = format!("Close {}", self.name(*node));
                let there = self.sources.contains_key(node);
                self.drop_source(*node);
                let closed = message(json!({ "Closed": { "nodes": [node] } }));
                (line, if there { vec![closed] } else { vec![] })
            }
            Request::Sync { callback } => (
                "Sync".into(),
                vec![message(json!({ "Done": { "callback": callback } }))],
            ),
            other => panic!("the share sent {}", other.name()),
        }
    }

    fn name(&self, node: LocalId) -> String {
        self.sources
            .get(&node)
            .map_or("a closed source".into(), |(kind, _, _)| format!("{kind:?}"))
    }

    fn events(&mut self, request: &StreamRequest) -> (String, Option<EventFrame>) {
        let frame = |value: Value| Some(serde_json::from_value(value).unwrap());
        match request {
            StreamRequest::Create { nonce, .. } => {
                let live = self.streams.values().any(|published| *published);
                if self.already_streaming > 0 || live {
                    self.already_streaming = self.already_streaming.saturating_sub(1);
                    let error = json!({ "op": 8, "code": "already_streaming", "message": "busy" });
                    let answer = json!({ "op": 0, "nonce": nonce, "data": error });
                    return ("op 8".into(), frame(answer));
                }
                // One never published is replaced.
                self.streams.clear();
                self.granted += 1;
                let key = format!("k{}", self.granted);
                self.streams.insert(key.clone(), false);
                let answer = json!({ "op": 12, "nonce": nonce, "data": { "stream_key": key } });
                ("op 8".into(), frame(answer))
            }
            StreamRequest::End(key) => {
                let there = self.streams.remove(key.as_str()).is_some();
                let error = json!({ "op": 11, "code": "stream_not_found", "message": "gone" });
                let answer = json!({ "op": 0, "data": error });
                (
                    format!("op 11 {key}"),
                    if there { None } else { frame(answer) },
                )
            }
        }
    }
}

struct World<M = FakeMedia> {
    now: Instant,
    share: Share,
    matcher: RequestMatcher,
    budget: TransportBudget,
    media: M,
    /// The router's capabilities, as the node sends them.
    router: Value,
    keys: FakeKeys,
    server: Server,
    /// What was answered and told, not handed to the share yet.
    inbox: VecDeque<News>,
    log: Vec<String>,
    told: Vec<ShareEvent>,
    /// Whether the event socket is up.
    events_up: bool,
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

fn options() -> ShareOptions {
    ShareOptions {
        fps: 60,
        height: 1080,
        optimize: Optimize::Motion,
        codec: PreferredCodec::Automatic,
        sound: ShareSound::Off,
    }
}

fn with_sound() -> ShareOptions {
    ShareOptions {
        sound: ShareSound::System,
        ..options()
    }
}

fn desktop(options: ShareOptions) -> ShareRequest {
    ShareRequest {
        target: ShareTarget::AskTheDesktop,
        options,
    }
}

fn window(handle: u32, options: ShareOptions) -> ShareRequest {
    ShareRequest {
        target: ShareTarget::Source(format!("window:{handle}:0")),
        options,
    }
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

fn ended(reason: &str) -> ShareEvent {
    ShareEvent::Notice(share_ended(reason))
}

fn unchanged(reason: &str) -> ShareEvent {
    ShareEvent::Notice(Notice::ShareUnchanged {
        source: VideoSource::Screen,
        reason: reason.into(),
    })
}

fn live(options: ShareOptions, codec: &str, hardware: bool) -> ShareEvent {
    ShareEvent::State(ShareState::Live {
        paused: false,
        options: Some(options),
        preview: None,
        codec: codec.into(),
        hardware,
        width: 1920,
        height: 1080,
    })
}

const OFF: ShareEvent = ShareEvent::State(ShareState::Off);
const STARTING: ShareEvent = ShareEvent::State(ShareState::Starting);

impl<M: WorldMedia> World<M> {
    /// In a channel, keyed, with nothing shared.
    fn with_media(setup: ShareSetup, media: M, router: Value, transport: Value) -> Self {
        let mut world = Self {
            now: Instant::now(),
            share: Share::new(setup, None),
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
            events_up: true,
        };
        world.enter();
        world.log.clear();
        world
    }

    /// What the session tells its share once it is ready.
    fn enter(&mut self) {
        let router = self.router.clone();
        self.with(|share, cx| {
            share.set_router_capabilities(router, cx);
            share.set_channel(&channel("10"), cx);
            share.sending_key(Some(key(1)), cx);
            share.media_ready(true, cx);
        });
    }

    /// One entry into the share, and then what it asked for goes where it goes.
    fn with<T>(&mut self, entry: impl FnOnce(&mut Share, &mut Cx<'_>) -> T) -> T {
        let mut cx = Cx {
            now: self.now,
            matcher: &mut self.matcher,
            budget: &mut self.budget,
            keys: &mut self.keys,
            media: self.media.share(),
        };
        let result = entry(&mut self.share, &mut cx);
        self.pump();
        result
    }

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
        if self.events_up {
            for request in self.share.take_requests() {
                let (line, answer) = self.server.events(&request);
                self.log.push(line);
                self.inbox.extend(answer.map(News::Event));
            }
        }
        self.inbox
            .extend(self.media.take_answers().into_iter().map(News::Media));
        self.told.append(&mut self.share.take_events());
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
                    self.with(|share, cx| share.closed(nodes, cx));
                }
                for settled in self.matcher.take_settled() {
                    self.with(|share, cx| share.settled(&settled, cx));
                }
            }
            News::Event(frame) => {
                assert!(self.with(|share, cx| share.event_answer(&frame, cx)));
            }
            News::Media(input) => self.with(|share, cx| share.input(input, cx)),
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

    fn start(&mut self, request: ShareRequest) {
        self.with(|share, cx| share.start(request, cx));
    }

    fn stop(&mut self) {
        self.with(|share, cx| share.stop(cx));
    }

    fn retune(&mut self, options: ShareOptions) {
        self.with(|share, cx| share.retune(options, cx));
        self.settle();
    }

    /// Moves the time to the share's next deadline and acts on it.
    fn next_deadline(&mut self) -> Duration {
        let at = self.share.deadline().expect("nothing is due");
        let after = at.saturating_duration_since(self.now);
        self.now = at;
        self.with(|share, cx| share.tick(cx));
        assert_ne!(self.share.deadline(), Some(at), "a deadline acted on stays");
        after
    }

    /// Nothing of a share is left anywhere.
    fn assert_clean(&mut self, when: &str) {
        let log = &self.log;
        assert_eq!(
            self.server.streams,
            BTreeMap::new(),
            "{when}: a lease is left: {log:?}"
        );
        assert!(
            self.server.transports.is_empty(),
            "{when}: a transport is left: {log:?}"
        );
        assert_eq!(
            self.budget.state(TransportSlot::Share),
            SlotState::Empty,
            "{when}: {log:?}"
        );
        assert!(
            self.keys.held.is_empty(),
            "{when}: a key id is left: {log:?}"
        );
        assert_eq!(self.media.left(), None, "{when}: {log:?}");
        assert_eq!(self.share.shown, ShareState::Off, "{when}: {log:?}");
        assert_eq!(self.share.deadline(), None, "{when}: {log:?}");
    }
}

impl World {
    /// In a channel on Linux, keyed, with nothing shared.
    fn new() -> Self {
        Self::on(Platform::Linux)
    }

    fn on(platform: Platform) -> Self {
        let setup = ShareSetup {
            platform,
            pid: 42,
            ..ShareSetup::new(10_000, false, false)
        };
        let transport = json!({ "id": "t" });
        Self::with_media(setup, FakeMedia::default(), json!({}), transport)
    }

    /// A share that is live, what led there forgotten.
    fn live(options: ShareOptions) -> Self {
        let mut world = Self::new();
        world.start(desktop(options));
        world.settle();
        world.forget();
        world
    }

    fn live_window(options: ShareOptions) -> Self {
        let mut world = Self::on(Platform::Windows);
        world.start(window(7, options));
        world.settle();
        world.forget();
        world
    }

    fn forget(&mut self) {
        assert!(
            matches!(self.share.shown, ShareState::Live { .. }),
            "not live: {:?}",
            self.log
        );
        self.log.clear();
        self.told.clear();
    }

    fn engine(&mut self, event: Event) {
        let sender = self.share.sender().expect("no engine");
        self.with(|share, cx| share.input(ShareInput::Engine(sender, Box::new(event)), cx));
    }

    fn source_fails(&mut self, message: &str) {
        let message = message.to_owned();
        self.engine(Event::Call(CallNews::SourceFailed { message }));
    }

    fn capture(&mut self, news: CaptureNews) {
        let id = self.share.run.as_ref().expect("no share").capture.id;
        self.with(|share, cx| share.input(ShareInput::Capture(id, news), cx));
    }

    fn next_capture(&mut self, news: CaptureNews) {
        let run = self.share.run.as_ref().expect("no share");
        let id = run.next.as_ref().expect("nothing next").capture.id;
        self.with(|share, cx| share.input(ShareInput::Capture(id, news), cx));
    }

    /// Time passes with the engine reporting each second.
    fn pass(&mut self, seconds: u64, codec: VideoCodec, hardware: bool) {
        for _ in 0..seconds {
            self.now += SECOND;
            self.engine(Event::Stats(stats(codec, hardware)));
        }
    }

    fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    fn take_told(&mut self) -> Vec<ShareEvent> {
        std::mem::take(&mut self.told)
    }

    /// The voice session is gone and everything of it on the node; a new one is ready.
    fn new_session(&mut self) {
        self.lose_session();
        self.matcher = ready_matcher();
        self.with(|share, cx| {
            share.set_router_capabilities(json!({}), cx);
            share.set_channel(&channel("10"), cx);
            share.tick(cx);
        });
    }

    fn lose_session(&mut self) {
        self.matcher.close("gone");
        self.matcher.take_settled();
        self.budget.reset();
        self.inbox.retain(|news| !matches!(news, News::Node(_)));
        for node in self.server.sources.keys().copied().collect::<Vec<_>>() {
            self.server.drop_source(node);
        }
        self.server.transports.clear();
        self.with(|share, cx| share.session_ended(cx));
    }
}

// ─── From asked for to live ──────────────────────────────────────

const ENGINE: &str = "engine H264High 5000k to 10000k kid 1 key 1 for k1";

#[test]
fn a_share_with_sound_goes_live_step_by_step() {
    let mut world = World::new();
    world.start(desktop(with_sound()));
    assert_eq!(world.take_log(), ["capture desktop at 60 token none"]);
    assert_eq!(world.take_told(), [STARTING]);
    assert_eq!(
        world.share.deadline(),
        None,
        "a person may take as long as they like"
    );

    // The capture runs: only now the stream is leased, and the source is built beside that.
    world.step();
    assert_eq!(world.take_log(), ["build H264High 1920x1080@60 hw", "op 8"]);
    assert_eq!(world.share.deadline(), Some(world.now + SECOND * 10));
    // The lease, then the source; the transport waits for the lease alone.
    world.step();
    assert_eq!(world.take_log(), ["CreateTransport"]);
    while world.share.sender().is_none() {
        assert!(world.step());
    }
    assert!(!world.share.sends(), "not before its transport connects");
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "engine H264High 5000k to 10000k kid 1 key 1 for k1 with sound",
            "ConnectTransport",
            "CreateSource Stream picture#1 in k1",
            "CreateSource StreamAudio sound#2 in k1",
            "start hw",
            "start audio Captured(System)",
        ]
    );
    assert_eq!(world.take_told(), [live(with_sound(), "H264High", true)]);
    assert!(world.share.has_sound());
    assert!(world.share.sends());
    assert_eq!(world.share.restore_token(), Some("t"));
}

#[test]
fn a_share_without_sound_asks_for_none() {
    let mut world = World::new();
    world.start(desktop(options()));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "capture desktop at 60 token none",
            "build H264High 1920x1080@60 hw",
            "op 8",
            "CreateTransport",
            ENGINE,
            "ConnectTransport",
            "CreateSource Stream picture#1 in k1",
            "start hw",
        ]
    );
    assert!(!world.share.has_sound());
}

#[test]
fn a_no_in_the_desktops_dialog_is_off_without_a_word() {
    let mut world = World::new();
    world.media.captures_run = false;
    world.start(desktop(options()));
    world.capture(CaptureNews::Cancelled);
    assert_eq!(world.told, [STARTING, OFF]);
    world.assert_clean("after the no");
}

#[test]
fn a_capture_that_fails_or_never_runs_ends_the_share_with_its_reason() {
    let mut world = World::new();
    world.media.captures_run = false;
    world.start(desktop(options()));
    world.capture(CaptureNews::Failed("no portal".into()));
    assert_eq!(world.told, [STARTING, ended("no portal"), OFF]);
    world.assert_clean("after the failure");

    let mut world = World::on(Platform::Windows);
    world.media.captures_run = false;
    world.start(window(7, options()));
    assert_eq!(world.next_deadline(), SECOND * 10);
    assert_eq!(
        world.told,
        [STARTING, ended("nothing could be captured"), OFF]
    );
    world.assert_clean("after ten seconds");
}

#[test]
fn a_share_is_refused_before_anything_opens_when_it_could_not_be_sent() {
    let refused = |world: &mut World, reason: &str| {
        world.start(desktop(options()));
        assert_eq!(world.take_told(), [ended(reason)]);
        assert_eq!(world.take_log(), Vec::<String>::new());
    };
    let mut world = World::new();
    world.with(|share, cx| share.media_ready(false, cx));
    refused(&mut world, "the call's encryption is not ready yet");

    let mut world = World::new();
    world.matcher = RequestMatcher::default();
    refused(&mut world, "not connected to the call");

    let mut world = World::new();
    let vp8 = codecs(&[pylon_voice_signal::VideoCodec::Vp8]);
    world.with(|share, cx| share.set_codecs(Some(&vp8), cx));
    refused(
        &mut world,
        "this channel takes no video that can be sent from here",
    );

    let mut world = World::new();
    world.start(window(7, options()));
    assert_eq!(
        world.take_told(),
        [ended(
            "only the desktop's own dialog can choose what is shared here"
        )]
    );
}

#[test]
fn a_stream_refused_or_never_answered_ends_the_share() {
    let mut world = World::new();
    world.server.already_streaming = 1;
    world.start(desktop(options()));
    world.settle();
    assert_eq!(world.told, [STARTING, ended("busy"), OFF]);
    world.assert_clean("after the refusal");

    let mut world = World::new();
    world.events_up = false;
    world.start(desktop(options()));
    world.settle();
    assert_eq!(world.next_deadline(), SECOND * 10);
    assert_eq!(
        world.told,
        [
            STARTING,
            ended("the server did not answer the share's request"),
            OFF
        ]
    );
    world.events_up = true;
    world.with(|share, cx| share.tick(cx));
    world.settle();
    assert!(!world.log.contains(&"op 8".into()), "it is not sent later");
    world.assert_clean("after no answer");
}

#[test]
fn a_transport_or_a_source_the_node_refuses_ends_the_share() {
    for name in ["CreateTransport", "ConnectTransport", "CreateSource"] {
        let mut world = World::new();
        world.server.refuses.push_back((name, ErrorCode::Internal));
        world.start(desktop(options()));
        world.settle();
        assert!(
            matches!(
                &world.told[..],
                [STARTING, ShareEvent::Notice(Notice::ShareEnded { reason: Some(reason), .. }), OFF]
                    if reason.contains(name)
            ),
            "{name}: {:?}",
            world.told
        );
        world.assert_clean(name);
    }
}

#[test]
fn an_engine_that_does_not_open_or_gets_no_key_id_ends_the_share() {
    let mut world = World::new();
    world.media.opens_fail = Some("no socket".into());
    world.start(desktop(options()));
    world.settle();
    let reason = "the share's engine did not open: no socket";
    assert_eq!(world.told, [STARTING, ended(reason), OFF]);
    world.assert_clean("after the engine");

    let mut world = World::new();
    world.keys.none_left = true;
    world.start(desktop(options()));
    world.settle();
    assert_eq!(
        world.told,
        [STARTING, ended("no key for the share: no-kid"), OFF]
    );
    world.assert_clean("after the key id");
}

#[test]
fn without_a_sending_key_the_engine_waits_and_opens_with_the_one_that_comes() {
    let mut world = World::new();
    world.start(desktop(options()));
    world.step();
    world.keys.epoch = None;
    world.with(|share, cx| share.sending_key(None, cx));
    world.settle();
    assert_eq!(world.log.last().unwrap(), "CreateTransport");
    world.keys.epoch = Some(2);
    world.take_log();
    world.with(|share, cx| share.sending_key(Some(key(2)), cx));
    assert_eq!(
        world.take_log(),
        [
            "engine H264High 5000k to 10000k kid 1 key 2 for k1",
            "ConnectTransport"
        ]
    );
}

#[test]
fn a_stream_held_too_long_before_its_engine_is_exchanged_for_another() {
    let mut world = World::new();
    world.start(desktop(options()));
    world.step();
    world.keys.epoch = None;
    world.with(|share, cx| share.sending_key(None, cx));
    world.settle();
    world.take_log();
    world.now += SECOND * 25;
    world.keys.epoch = Some(2);
    world.with(|share, cx| share.sending_key(Some(key(2)), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "op 11 k1",
            "op 8",
            "engine H264High 5000k to 10000k kid 1 key 2 for k2",
            "ConnectTransport",
            "CreateSource Stream picture#1 in k2",
            "start hw",
        ],
        "on the transport there is"
    );
}

#[test]
fn an_engine_opened_while_no_media_may_flow_is_paused_before_it_connects() {
    let mut world = World::new();
    world.start(desktop(options()));
    world.step();
    world.with(|share, cx| share.media_ready(false, cx));
    world.settle();
    let log = world.take_log();
    let at = log.iter().position(|line| line == ENGINE).unwrap();
    assert_eq!(log[at + 1..at + 3], ["pause", "ConnectTransport"]);
    world.with(|share, cx| share.media_ready(true, cx));
    assert_eq!(world.take_log(), ["resume"]);
}

#[test]
fn sound_that_cannot_be_had_leaves_the_picture() {
    let lost = |text: &str| ShareEvent::Notice(Notice::ShareSoundLost(text.into()));
    // The engine cannot send it.
    let mut world = World::new();
    world.media.audio_error = Some("no Opus".into());
    world.start(desktop(with_sound()));
    world.settle();
    assert_eq!(
        world.take_told(),
        [
            STARTING,
            lost("no Opus"),
            live(with_sound(), "H264High", true)
        ]
    );
    assert!(!world.log.iter().any(|line| line.contains("StreamAudio")));

    // The sound asked for does not exist here: said once.
    let shared_app = ShareOptions {
        sound: ShareSound::SharedApp,
        ..options()
    };
    let mut world = World::new();
    world.start(desktop(shared_app.clone()));
    world.settle();
    assert_eq!(
        world.take_told(),
        [
            STARTING,
            lost("the sound of the shared program can only be had for a window"),
            live(shared_app, "H264High", true)
        ]
    );
}

#[test]
fn sound_the_node_refuses_is_ended_at_the_engine_and_told_of() {
    let mut world = World::live(options());
    world
        .server
        .refuses
        .push_back(("CreateSource", ErrorCode::NotSupported));
    world.retune(with_sound());
    assert_eq!(
        world.take_log(),
        [
            "add audio",
            "CreateSource StreamAudio sound#2 in k1",
            "end audio"
        ]
    );
    assert!(matches!(
        world.told.last(),
        Some(ShareEvent::Notice(Notice::ShareSoundLost(_)))
    ));
    assert!(matches!(world.share.shown, ShareState::Live { .. }));
}

// ─── Stopped, and what else ends it, at every state ──────────────

/// Runs `end` after each number of answers a share needs to be live, then hands over all there is.
fn at_every_state(sound: ShareOptions, end: impl Fn(&mut World, usize)) {
    let mut whole = World::new();
    whole.start(desktop(sound.clone()));
    let mut steps = 0;
    while whole.step() {
        steps += 1;
    }
    assert!(steps >= 8, "a share takes more answers than {steps}");
    for step in 0..=steps {
        let mut world = World::new();
        world.start(desktop(sound.clone()));
        for _ in 0..step {
            assert!(world.step());
        }
        end(&mut world, step);
        world.settle();
        world.assert_clean(&format!("ended after {step} answers"));
    }
}

#[test]
fn a_stop_at_every_state_leaves_no_lease_no_transport_and_no_key_id() {
    for options in [options(), with_sound()] {
        at_every_state(options, |world, _| {
            world.take_told();
            world.stop();
            world.settle();
            assert_eq!(world.told, [OFF], "a stop says nothing else");
        });
    }
}

#[test]
fn a_stop_while_no_socket_carries_the_session_is_made_good_after_the_resume() {
    at_every_state(with_sound(), |world, _| {
        world.matcher.detach("cut");
        world.events_up = false;
        world.stop();
        assert!(!world.log.contains(&"CloseTransport".into()));
        world.matcher.resume().unwrap();
        world.events_up = true;
        world.with(|share, cx| share.tick(cx));
    });
}

#[test]
fn a_session_that_ends_and_then_a_stop_leaves_nothing_at_every_state() {
    at_every_state(with_sound(), |world, _| {
        world.new_session();
        world.stop();
    });
    at_every_state(with_sound(), |world, _| {
        world.lose_session();
        world.stop();
        world.settle();
        world.matcher = ready_matcher();
        world.with(|share, cx| share.tick(cx));
    });
}

#[test]
fn a_leave_leaves_nothing_at_every_state() {
    at_every_state(with_sound(), |world, step| {
        world.with(|share, cx| share.silence(cx));
        assert!(world.media.captures.is_empty());
        let there = world.share.run.as_ref().unwrap().transport.is_some();
        let ticket = world.with(|share, cx| share.shutdown(cx));
        assert_eq!(ticket.is_some(), there, "after {step} answers");
        world.start(desktop(options()));
        assert!(world.share.run.is_none(), "nothing starts while we leave");
    });
}

#[test]
fn once_a_leave_began_what_the_captures_and_the_engine_tell_changes_nothing() {
    let source_failed = |message: &str| {
        Event::Call(CallNews::SourceFailed {
            message: message.into(),
        })
    };
    let late: [&dyn Fn(&mut World); 5] = [
        &|world| world.engine(source_failed("its capture ended")),
        &|world| {
            world.engine(Event::EncoderFailed {
                codec: VideoCodec::H264High,
                message: "its capture ended".into(),
            });
        },
        &|world| world.capture(CaptureNews::Ended),
        &|world| world.engine(Event::Closed(CloseReason::Requested)),
        &|world| {
            let sender = world.share.sender().unwrap();
            world.with(|share, cx| share.input(ShareInput::EngineLost(sender), cx));
        },
    ];
    for (n, comes_late) in late.iter().enumerate() {
        let mut world = World::live(options());
        world.with(|share, cx| share.silence(cx));
        assert_eq!(world.take_log(), ["pause", "drop capture"]);
        comes_late(&mut world);
        world.settle();
        assert_eq!(world.take_log(), [""; 0], "news {n}");
        assert_eq!(world.take_told(), [], "news {n}");
        assert!(world.with(|share, cx| share.shutdown(cx)).is_some());
        world.settle();
        assert_eq!(world.take_told(), [OFF], "news {n}");
        world.assert_clean("after the leave");
    }
}

#[test]
fn a_move_to_another_channel_ends_it_at_every_state_and_says_nothing() {
    at_every_state(with_sound(), |world, _| {
        world.take_told();
        // The backend takes the stream back, and the node closes the sources, not the transport.
        world.server.streams.clear();
        let nodes: Vec<LocalId> = world.server.sources.keys().copied().collect();
        world.server.sources.clear();
        if !nodes.is_empty() {
            world.with(|share, cx| share.closed(&nodes, cx));
        }
        world.with(|share, cx| share.set_channel(&channel("11"), cx));
        world.settle();
        world.now += SECOND * 2;
        world.with(|share, cx| share.tick(cx));
        assert_eq!(world.told, [OFF]);
    });
}

#[test]
fn a_move_closes_the_transport_alone_and_gives_no_stream_back() {
    let mut world = World::live(with_sound());
    world.server.streams.clear();
    world.server.sources.clear();
    world.with(|share, cx| share.set_channel(&channel("11"), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        ["pause", "drop capture", "close engine", "CloseTransport"]
    );
    world.assert_clean("after the move");
}

#[test]
fn a_stop_undoes_everything_in_order_and_is_off_once_the_engine_is_closed() {
    let mut world = World::live(with_sound());
    world.stop();
    assert_eq!(
        world.take_log(),
        [
            "pause",
            "drop capture",
            "close engine",
            "Close StreamAudio",
            "Close Stream",
            "CloseTransport",
            "op 11 k1",
        ]
    );
    assert_eq!(world.keys.held.len(), 1, "until the engine is closed");
    assert_eq!(world.take_told(), []);
    assert!(world.share.is_closing());
    world.settle();
    assert_eq!(world.take_told(), [OFF]);
    world.assert_clean("after the stop");
}

#[test]
fn an_engine_that_does_not_close_is_left_behind_after_two_seconds() {
    let mut world = World::live(options());
    world.media.closes = false;
    world.stop();
    world.settle();
    assert_eq!(world.take_told(), []);
    assert_eq!(world.next_deadline(), SECOND * 2);
    assert_eq!(world.take_told(), [OFF]);
    world.assert_clean("without the engine's word");
}

#[test]
fn a_stream_granted_after_the_stop_is_given_back() {
    let mut world = World::new();
    world.start(desktop(options()));
    world.step();
    assert_eq!(world.server.streams.len(), 1, "granted, not heard of yet");
    world.stop();
    world.take_log();
    world.settle();
    assert_eq!(world.take_log(), ["op 11 k1"]);
    world.assert_clean("after the late grant");
}

#[test]
fn a_new_share_waits_for_the_old_ones_transport_to_be_closed() {
    let mut world = World::live(options());
    let sender = world.share.sender();
    world.stop();
    world.start(desktop(options()));
    // All but the node's answers.
    let (node, rest): (Vec<News>, Vec<News>) = std::mem::take(&mut world.inbox)
        .into_iter()
        .partition(|news| matches!(news, News::Node(_)));
    world.inbox = rest.into();
    world.settle();
    assert!(!world.log.contains(&"CreateTransport".into()));
    assert!(
        !world.told.contains(&OFF),
        "another share is on its way: {:?}",
        world.told
    );
    world.inbox = node.into();
    world.settle();
    let log = world.take_log();
    assert_eq!(log.last().unwrap(), "start hw");
    assert!(
        log.contains(&"capture desktop at 60 token t".into()),
        "{log:?}"
    );
    assert_ne!(world.share.sender(), sender);
}

// ─── While live ──────────────────────────────────────────────────

#[test]
fn a_new_key_is_set_and_without_one_nothing_is_sent() {
    let mut world = World::live(options());
    world.with(|share, cx| share.sending_key(Some(key(2)), cx));
    assert_eq!(world.take_log(), ["key 2"]);
    world.with(|share, cx| share.sending_key(None, cx));
    assert_eq!(world.take_log(), ["pause"]);
    world.with(|share, cx| share.sending_key(Some(key(3)), cx));
    assert_eq!(world.take_log(), ["key 3", "resume"]);
    world.with(|share, cx| share.media_ready(false, cx));
    assert_eq!(world.take_log(), ["pause"]);
    world.with(|share, cx| share.media_ready(true, cx));
    assert_eq!(world.take_log(), ["resume"]);
    world.with(Share::send_key_frame);
    assert_eq!(world.take_log(), ["key frame"]);
    assert_eq!(world.take_told(), [], "the viewers' picture is not paused");
}

#[test]
fn a_pause_goes_to_both_sources_and_the_engine_and_is_told_a_new_session() {
    let mut world = World::live(with_sound());
    world.with(|share, cx| share.pause(true, cx));
    assert_eq!(
        world.take_log(),
        [
            "pause",
            "SetSourcePaused Stream true",
            "SetSourcePaused StreamAudio true"
        ]
    );
    assert!(matches!(
        world.take_told()[..],
        [ShareEvent::State(ShareState::Live { paused: true, .. })]
    ));
    // A key that goes and comes does not end the person's pause.
    world.with(|share, cx| share.sending_key(None, cx));
    world.with(|share, cx| share.sending_key(Some(key(2)), cx));
    assert_eq!(world.take_log(), ["key 2"]);

    world.new_session();
    world.settle();
    let log = world.take_log();
    assert!(log.contains(&"SetSourcePaused Stream true".into()));
    assert!(log.contains(&"SetSourcePaused StreamAudio true".into()));
    assert!(!log.contains(&"resume".into()));

    world.with(|share, cx| share.pause(false, cx));
    assert_eq!(
        world.take_log(),
        [
            "resume",
            "SetSourcePaused Stream false",
            "SetSourcePaused StreamAudio false"
        ]
    );
}

#[test]
fn a_pause_during_a_codec_change_reaches_the_new_source() {
    use pylon_voice_signal::VideoCodec as C;
    let mut world = World::live(options());
    world.with(|share, cx| share.set_codecs(Some(&codecs(&[C::H264])), cx));
    world.with(|share, cx| share.pause(true, cx));
    // The source the node is replacing would never hear of it.
    assert!(!world.log.iter().any(|line| line.contains("SetSource")));
    world.settle();
    assert_eq!(world.log.last().unwrap(), "SetSourcePaused Stream true");

    // One that replaces a paused source is paused by the node itself.
    world.take_log();
    world.with(|share, cx| share.set_codecs(Some(&codecs(&[C::H264High])), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "set codec H264High",
            "CreateSource Stream picture#3 in k1 for Stream",
            "start stream"
        ]
    );
}

#[test]
fn a_codec_the_channel_no_longer_takes_gives_way_on_the_same_stream_and_source() {
    use pylon_voice_signal::VideoCodec as C;
    let mut world = World::live(options());
    world.with(|share, cx| share.set_codecs(Some(&codecs(&[C::Vp9, C::H264])), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "set codec H264",
            "CreateSource Stream picture#2 in k1 for Stream",
            "start stream"
        ]
    );
    world.engine(Event::Stats(stats(VideoCodec::H264, true)));
    assert_eq!(world.take_told(), [live(options(), "H264", true)]);
    // Allowed again: nothing moves back up.
    world.with(|share, cx| share.set_codecs(Some(&codecs(&[C::H264High, C::H264])), cx));
    // None left: the share goes on as it is.
    world.with(|share, cx| share.set_codecs(Some(&codecs(&[C::Vp8])), cx));
    world.settle();
    assert_eq!(world.take_log(), Vec::<String>::new());
    assert_eq!(world.take_told(), []);
}

#[test]
fn a_codec_that_goes_before_the_node_has_the_source_is_changed_before_it_is_published() {
    use pylon_voice_signal::VideoCodec as C;
    let mut world = World::new();
    world.start(desktop(options()));
    while !world.log.contains(&"ConnectTransport".into()) {
        assert!(world.step());
    }
    world.take_log();
    world.with(|share, cx| share.set_codecs(Some(&codecs(&[C::H264])), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "drop source",
            "build H264 1920x1080@60 hw",
            "set codec H264",
            "CreateSource Stream picture#2 in k1",
            "start hw",
        ]
    );
}

#[test]
fn a_codec_the_node_refuses_before_we_heard_of_the_change_gives_way() {
    let mut world = World::new();
    world
        .server
        .refuses
        .push_back(("CreateSource", ErrorCode::InvalidArgument));
    world.start(desktop(options()));
    world.settle();
    let log = world.take_log();
    assert!(log.contains(&"CreateSource Stream picture#1 in k1".into()));
    assert!(log.contains(&"CreateSource Stream picture#2 in k1".into()));
    assert!(log.contains(&"set codec H264".into()));
    assert!(matches!(world.share.shown, ShareState::Live { .. }));
}

fn av1() -> ShareOptions {
    ShareOptions {
        codec: PreferredCodec::Av1,
        ..options()
    }
}

#[test]
fn an_av1_encoder_that_does_not_open_gives_way_to_h264_in_hardware() {
    let mut world = World::new();
    world.media.hardware.push(VideoCodec::Av1);
    world.start(desktop(av1()));
    world.settle();
    world.forget();
    world.engine(Event::EncoderFailed {
        codec: VideoCodec::Av1,
        message: "no".into(),
    });
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "set codec H264High",
            "CreateSource Stream picture#2 in k1 for Stream",
            "start stream"
        ],
        "the source stays, the engine asks it to change"
    );
    // The same news again is of a codec the stream has left.
    world.engine(Event::EncoderFailed {
        codec: VideoCodec::Av1,
        message: "no".into(),
    });
    assert_eq!(world.take_log(), Vec::<String>::new());

    // Where the encoder opens as the source is built, the next source is of the next codec.
    let mut world = World::new();
    world.media.hardware.push(VideoCodec::Av1);
    world.media.builds_fail.push_back("no AV1".into());
    world.start(desktop(av1()));
    world.settle();
    let builds: Vec<String> = world
        .take_log()
        .into_iter()
        .filter(|line| line.starts_with("build"))
        .collect();
    assert_eq!(
        builds,
        [
            "build AV1 1920x1080@60 hw",
            "build H264High 1920x1080@60 hw"
        ]
    );
}

#[test]
fn a_capture_that_ends_ends_the_share_and_says_so() {
    for news in [CaptureNews::Ended, CaptureNews::Failed("broke".into())] {
        let mut world = World::live(options());
        world.capture(news);
        world.settle();
        assert_eq!(world.take_told(), [ended(WENT_AWAY), OFF]);
        world.assert_clean("after the capture");
    }
    // A size that changes is the pipeline's to follow.
    let mut world = World::live(options());
    world.capture(CaptureNews::Changed {
        width: 800,
        height: 600,
    });
    assert_eq!(world.take_log(), Vec::<String>::new());
}

#[test]
fn sound_that_ends_closes_its_source_and_the_picture_goes_on() {
    let mut world = World::live(with_sound());
    world.engine(Event::AudioFailed {
        message: "gone".into(),
    });
    world.settle();
    assert_eq!(world.take_log(), ["Close StreamAudio"]);
    let lost = ShareEvent::Notice(Notice::ShareSoundLost("gone".into()));
    assert_eq!(world.take_told(), [lost]);
    assert!(!world.share.has_sound());
    // It comes back only when sound is asked for anew.
    let slower = ShareOptions {
        fps: 30,
        ..with_sound()
    };
    world.retune(slower);
    assert!(!world.log.contains(&"add audio".into()));
    world.retune(options());
    world.retune(with_sound());
    assert!(world.share.has_sound());
}

#[test]
fn sources_the_server_closes_end_the_share_or_its_sound() {
    let mut world = World::live(with_sound());
    let node = |world: &World, kind: SourceType| {
        *world
            .server
            .sources
            .iter()
            .find(|(_, (other, _, _))| *other == kind)
            .unwrap()
            .0
    };
    let sound = node(&world, SourceType::StreamAudio);
    world.server.drop_source(sound);
    world.with(|share, cx| share.closed(&[sound], cx));
    assert_eq!(world.take_log(), ["end audio"]);
    let lost = Notice::ShareSoundLost("the server ended the share's sound".into());
    assert_eq!(world.take_told(), [ShareEvent::Notice(lost)]);

    let picture = node(&world, SourceType::Stream);
    world.server.drop_source(picture);
    world.with(|share, cx| share.closed(&[picture], cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "pause",
            "drop capture",
            "close engine",
            "CloseTransport",
            "op 11 k1"
        ]
    );
    // Why is said a moment later: we might have moved.
    assert_eq!(world.take_told(), [OFF]);
    assert_eq!(world.next_deadline(), SECOND);
    assert_eq!(world.take_told(), [ended("the server ended the share")]);
    world.assert_clean("after the server's end");
}

#[test]
fn a_dead_path_is_restarted_and_the_share_goes_on() {
    let mut world = World::live(options());
    world.engine(Event::IceState(IceState::Disconnected));
    world.settle();
    assert_eq!(world.take_log(), ["RestartIce", "restart ice \"p\""]);
    let restarted = CallNews::IceRestart(IceRestartOutcome::Connected);
    world.engine(Event::Call(restarted));
    assert_eq!(world.share.flow(), Flow::Flowing);
    assert_eq!(world.take_told(), []);

    // While no socket carries the session the restart waits for one.
    world.matcher.detach("cut");
    world.engine(Event::IceState(IceState::Disconnected));
    assert_eq!(world.take_log(), Vec::<String>::new());
    world.matcher.resume().unwrap();
    world.with(|share, cx| share.tick(cx));
    assert_eq!(world.take_log(), ["RestartIce"]);
}

/// What publishing anew does from a live share without sound.
fn anew(stream: u32, picture: u32) -> Vec<String> {
    vec![
        "pause".into(),
        "close engine".into(),
        "build H264High 1920x1080@60 hw".into(),
        "Close Stream".into(),
        "CloseTransport".into(),
        format!("op 11 k{}", stream - 1),
        "op 8".into(),
        "CreateTransport".into(),
        format!("engine H264High 5000k to 10000k kid {stream} key 1 for k{stream}"),
        "ConnectTransport".into(),
        format!("CreateSource Stream picture#{picture} in k{stream}"),
        "start hw".into(),
    ]
}

fn fail_restart(world: &mut World) {
    world.engine(Event::IceState(IceState::Disconnected));
    world.settle();
    world.take_log();
    let reason = "timed out".into();
    let failed = CallNews::IceRestart(IceRestartOutcome::Failed { reason });
    world.engine(Event::Call(failed));
    world.settle();
}

#[test]
fn a_path_lost_for_good_is_another_stream_twice_in_a_minute_and_then_the_end() {
    let mut world = World::live(options());
    fail_restart(&mut world);
    assert_eq!(world.take_log(), anew(2, 2));
    assert_eq!(
        world.take_told(),
        [STARTING, live(options(), "H264High", true)]
    );
    world.pass(20, VideoCodec::H264High, true);
    fail_restart(&mut world);
    assert_eq!(world.take_log(), anew(3, 3));
    world.pass(20, VideoCodec::H264High, true);
    world.take_told();
    fail_restart(&mut world);
    assert_eq!(
        world.take_told(),
        [ended("the share's path is lost (restart_failed)"), OFF]
    );
    world.assert_clean("after the third");
}

#[test]
fn a_minute_after_it_was_published_anew_that_is_forgotten() {
    let mut world = World::live(options());
    for _ in 0..4 {
        fail_restart(&mut world);
        assert!(matches!(world.share.shown, ShareState::Live { .. }));
        world.pass(31, VideoCodec::H264High, true);
    }
}

#[test]
fn an_engine_that_says_nothing_for_five_seconds_or_stops_is_replaced() {
    let mut world = World::live(options());
    assert_eq!(world.next_deadline(), SECOND * 5);
    world.settle();
    assert_eq!(world.take_log(), anew(2, 2));

    let mut world = World::live(options());
    world.engine(Event::Closed(CloseReason::Disconnected));
    world.settle();
    assert_eq!(world.take_log(), anew(2, 2)[..].to_vec());

    // It panicked: its events ended without a word.
    let mut world = World::live(options());
    let sender = world.share.sender().unwrap();
    world.with(|share, cx| share.input(ShareInput::EngineLost(sender), cx));
    world.settle();
    assert_eq!(world.take_log(), anew(2, 2));
}

#[test]
fn a_transport_that_never_connects_is_replaced() {
    let mut world = World::new();
    world.start(desktop(options()));
    while world.share.sender().is_none() {
        assert!(world.step());
    }
    // The engine's word that it connected never comes.
    world.inbox.retain(|news| {
        !matches!(news, News::Media(ShareInput::Engine(_, event)) if **event == Event::Connected)
    });
    let connecting = world.now;
    while world.now < connecting + SECOND * 15 {
        world.next_deadline();
    }
    world.settle();
    assert_eq!(world.server.granted, 2);
    assert!(matches!(world.share.shown, ShareState::Live { .. }));
}

#[test]
fn a_new_voice_session_publishes_the_same_capture_under_another_stream() {
    let mut world = World::live(with_sound());
    world.new_session();
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "pause",
            "close engine",
            "build H264High 1920x1080@60 hw",
            "op 11 k1",
            "op 8",
            "CreateTransport",
            "engine H264High 5000k to 10000k kid 2 key 1 for k2 with sound",
            "ConnectTransport",
            "CreateSource Stream picture#3 in k2",
            "CreateSource StreamAudio sound#4 in k2",
            "start hw",
            "start audio Captured(System)",
        ]
    );
    assert_eq!(
        world.take_told(),
        [STARTING, live(with_sound(), "H264High", true)]
    );
    // However often: only what the share does by itself is counted.
    for _ in 0..4 {
        world.new_session();
        world.settle();
        assert!(matches!(world.share.shown, ShareState::Live { .. }));
    }
}

#[test]
fn a_new_voice_session_while_the_person_chooses_changes_nothing() {
    let mut world = World::new();
    world.media.captures_run = false;
    world.start(desktop(options()));
    world.take_log();
    world.new_session();
    assert_eq!(world.take_log(), Vec::<String>::new());
    let id = world.share.run.as_ref().unwrap().capture.id;
    world.with(|share, cx| share.input(ready(id, "t"), cx));
    world.settle();
    assert_eq!(world.log.last().unwrap(), "start hw");
}

#[test]
fn a_resumed_session_leaves_the_share_alone() {
    let mut world = World::live(options());
    world.matcher.detach("cut");
    world.pass(3, VideoCodec::H264High, true);
    world.matcher.resume().unwrap();
    world.with(|share, cx| share.tick(cx));
    world.settle();
    assert_eq!(world.take_log(), Vec::<String>::new());
    assert_eq!(world.take_told(), []);
}

#[test]
fn an_old_stream_that_still_counts_as_live_is_waited_out() {
    let mut world = World::live(options());
    world.server.already_streaming = 3;
    world.new_session();
    world.settle();
    for wait in [1, 2, 4] {
        // The new source is built, so nothing else is due.
        assert_eq!(world.next_deadline(), SECOND * wait);
        world.settle();
    }
    assert!(matches!(world.share.shown, ShareState::Live { .. }));

    let mut world = World::live(options());
    world.server.already_streaming = 4;
    world.new_session();
    world.settle();
    for _ in 0..3 {
        world.next_deadline();
        world.settle();
    }
    assert_eq!(world.take_told(), [STARTING, ended("busy"), OFF]);
    world.assert_clean("after four refusals");
}

// ─── Other options and another capture ───────────────────────────

#[test]
fn another_rate_or_size_is_another_source_on_the_same_stream() {
    let mut world = World::live(options());
    let changed = ShareOptions {
        fps: 30,
        height: 1440,
        optimize: Optimize::Detail,
        ..options()
    };
    world.retune(changed.clone());
    assert_eq!(
        world.take_log(),
        ["build H264High 2560x1440@30 hw", "replace source hw"]
    );
    assert_eq!(world.take_told(), [live(changed.clone(), "H264High", true)]);
    world.retune(changed);
    assert_eq!(world.take_log(), Vec::<String>::new());
}

#[test]
fn another_codec_is_another_stream_of_the_same_source() {
    let mut world = World::live(options());
    world.media.hardware.push(VideoCodec::Av1);
    world.retune(av1());
    assert_eq!(
        world.take_log(),
        [
            "set codec AV1",
            "CreateSource Stream picture#2 in k1 for Stream",
            "start stream"
        ]
    );
}

#[test]
fn sound_comes_changes_and_goes_beside_the_running_picture() {
    let mut world = World::live(options());
    world.retune(with_sound());
    assert_eq!(
        world.take_log(),
        [
            "add audio",
            "CreateSource StreamAudio sound#2 in k1",
            "start audio Captured(System)"
        ]
    );
    let apps = ShareOptions {
        sound: ShareSound::Apps(vec!["31".into()]),
        ..options()
    };
    world.retune(apps);
    assert_eq!(
        world.take_log(),
        [
            "end audio",
            "add audio",
            "CreateSource StreamAudio sound#3 in k1 for StreamAudio",
            "start audio Captured(App([\"31\"]))"
        ]
    );
    world.retune(options());
    assert_eq!(world.take_log(), ["end audio", "Close StreamAudio"]);
}

#[test]
fn options_changed_while_the_person_chooses_are_the_ones_it_starts_with() {
    let mut world = World::new();
    world.media.captures_run = false;
    world.start(desktop(options()));
    world.retune(ShareOptions {
        height: 720,
        ..options()
    });
    let id = world.share.run.as_ref().unwrap().capture.id;
    world.take_log();
    world.with(|share, cx| share.input(ready(id, "t"), cx));
    assert_eq!(world.take_log()[0], "build H264High 1280x720@60 hw");
}

#[test]
fn what_is_shared_next_takes_over_once_it_is_ready() {
    let mut world = World::live(options());
    world.media.captures_run = false;
    let next = ShareOptions {
        fps: 30,
        ..with_sound()
    };
    world.start(desktop(next.clone()));
    assert_eq!(
        world.take_log(),
        ["capture desktop at 60 token none"],
        "the dialog has to come: no token"
    );
    world.next_capture(CaptureNews::Ready {
        width: 1280,
        height: 720,
        restore_token: Some("t2".into()),
    });
    assert_eq!(world.take_log(), ["build H264High 1920x1080@30 hw"]);
    assert_eq!(world.take_told(), [], "the old one is what is shared");
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "replace source hw",
            "drop capture",
            "add audio",
            "CreateSource StreamAudio sound#2 in k1",
            "start audio Captured(System)",
        ]
    );
    assert_eq!(world.take_told(), [live(next, "H264High", true)]);
    assert_eq!(world.share.restore_token(), Some("t2"));
}

#[test]
fn what_is_shared_next_changes_nothing_when_it_is_refused_and_a_failure_is_said() {
    // The person's own no is known to them.
    let refusals = [
        (CaptureNews::Cancelled, None),
        (CaptureNews::Failed("no".into()), Some(unchanged("no"))),
    ];
    for (news, said) in refusals {
        let mut world = World::live(options());
        world.media.captures_run = false;
        world.start(desktop(with_sound()));
        world.next_capture(news);
        assert_eq!(world.take_log()[1..], ["drop capture"]);
        assert_eq!(world.take_told(), Vec::from_iter(said));
        world.stop();
        world.settle();
        world.assert_clean("after the refusal");
    }
    // Neither encoder takes it.
    let mut world = World::live(options());
    world.media.builds_fail = ["no hw".into(), "no sw".into()].into();
    world.start(desktop(options()));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "capture desktop at 60 token none",
            "build H264High 1920x1080@60 hw",
            "build H264High 1920x1080@60 sw",
            "drop capture"
        ]
    );
    assert_eq!(world.take_told(), [unchanged("no sw")]);
    // It names nothing that can be captured here.
    let mut world = World::live(options());
    world.start(ShareRequest {
        target: ShareTarget::Source("nothing".into()),
        options: options(),
    });
    assert_eq!(world.take_log(), [""; 0]);
    let told = world.take_told();
    assert!(
        matches!(
            &told[..],
            [ShareEvent::Notice(Notice::ShareUnchanged { .. })]
        ),
        "{told:?}"
    );
    // It never runs.
    let mut world = World::live_window(options());
    world.media.captures_run = false;
    world.start(window(8, options()));
    world.pass(9, VideoCodec::H264High, true);
    assert_eq!(world.next_deadline(), SECOND);
    assert_eq!(world.take_log().last().unwrap(), "drop capture");
    assert_eq!(
        world.take_told(),
        [unchanged("what was chosen could not be captured")]
    );
}

#[test]
fn a_window_followed_without_being_asked_for_that_cannot_be_captured_is_not_told_of() {
    let mut world = World::live_window(options());
    world.media.captures_run = false;
    let look = world.now;
    world.with(|share, cx| share.followed(look, Some("window:8:0".into()), cx));
    world.next_capture(CaptureNews::Failed("no".into()));
    assert_eq!(world.take_log().last().unwrap(), "drop capture");
    assert_eq!(world.take_told(), []);
}

#[test]
fn a_source_not_built_within_ten_seconds_counts_as_failed() {
    const LATE: &str = "the encoder did not open in time";
    // The GPU's, then the CPU's; the answer of the one given up changes nothing any more.
    let mut world = World::new();
    world.media.builds_hang = true;
    world.start(desktop(options()));
    world.settle();
    assert_eq!(
        world.take_log().last().unwrap(),
        "CreateSource Stream picture#1 in k1"
    );
    world.now += SECOND * 9;
    world.engine(Event::Stats(Stats::default()));
    let first = world
        .share
        .run
        .as_ref()
        .unwrap()
        .source
        .as_ref()
        .unwrap()
        .id;
    assert_eq!(world.next_deadline(), SECOND);
    assert_eq!(
        world.take_log(),
        ["drop source", "build H264High 1920x1080@60 sw"]
    );
    world.with(|share, cx| share.input(ShareInput::Source(first, Ok(())), cx));
    assert_eq!(world.take_log(), [""; 0]);
    assert_eq!(world.take_told(), [STARTING]);
    world.now += SECOND * 9;
    world.engine(Event::Stats(Stats::default()));
    assert_eq!(world.next_deadline(), SECOND);
    world.settle();
    assert_eq!(world.take_told(), [ended(LATE), OFF]);
    world.assert_clean("after both");

    // One for what is shared next: the running share stays.
    let mut world = World::live(options());
    world.media.builds_hang = true;
    world.start(desktop(options()));
    world.settle();
    world.pass(9, VideoCodec::H264High, true);
    assert_eq!(world.next_deadline(), SECOND);
    world.pass(9, VideoCodec::H264High, true);
    assert_eq!(world.next_deadline(), SECOND);
    assert_eq!(world.take_told(), [unchanged(LATE)]);
    assert!(world.share.run.as_ref().unwrap().next.is_none());
}

#[test]
fn what_is_shared_ends_while_the_next_is_chosen_only_if_that_is_refused() {
    let mut world = World::live(options());
    world.media.captures_run = false;
    world.start(desktop(options()));
    world.capture(CaptureNews::Ended);
    // The source of an ended capture ends too, which is no encoder's failure.
    world.source_fails("the source ended");
    assert_eq!(world.take_told(), []);
    let mut other = World::live(options());
    other.media.captures_run = false;
    other.start(desktop(options()));
    other.capture(CaptureNews::Ended);
    other.next_capture(CaptureNews::Cancelled);
    other.settle();
    assert_eq!(other.take_told(), [ended(WENT_AWAY), OFF]);
    other.assert_clean("after both");

    let run = world.share.run.as_ref().unwrap();
    let id = run.next.as_ref().unwrap().capture.id;
    world.take_log();
    world.with(|share, cx| share.input(ready(id, "t"), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "build H264High 1920x1080@60 hw",
            "replace source hw",
            "drop capture"
        ]
    );
}

#[test]
fn a_closed_window_waits_for_one_look_at_the_windows() {
    let shared_app = ShareOptions {
        sound: ShareSound::SharedApp,
        ..options()
    };
    let mut world = World::live_window(shared_app.clone());
    assert_eq!(world.share.followed_window(), Some("window:7:0"));
    let before = world.now;
    world.now += SECOND;
    world.capture(CaptureNews::Ended);
    // A look that began before the window closed says nothing about what came after.
    world.with(|share, cx| share.followed(before, None, cx));
    assert_eq!(world.take_told(), []);
    let look = world.now + SECOND;
    world.with(|share, cx| share.followed(look, Some("window:8:0".into()), cx));
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "capture window 8 at 60 token none",
            "build H264High 1920x1080@60 hw",
            "replace source hw",
            "drop capture",
            "end audio",
            "add audio",
            "CreateSource StreamAudio sound#3 in k1 for StreamAudio",
            "start audio Captured(App([\"window:8:0\"]))",
        ],
        "and its sound follows"
    );
    assert_eq!(world.share.followed_window(), Some("window:8:0"));
    assert_eq!(world.take_told(), []);

    world.capture(CaptureNews::Ended);
    let look = world.now;
    world.with(|share, cx| share.followed(look, None, cx));
    world.settle();
    assert_eq!(world.take_told(), [ended(WENT_AWAY), OFF]);
    world.assert_clean("after nothing was found");

    // No look comes at all.
    let mut world = World::live_window(options());
    world.capture(CaptureNews::Ended);
    let ended_at = world.now;
    while world.share.run.is_some() {
        world.pass(1, VideoCodec::H264High, true);
        world.with(|share, cx| share.tick(cx));
    }
    assert_eq!(world.now, ended_at + FOLLOW_LIMIT);
}

// ─── A failing encoder ───────────────────────────────────────────

#[test]
fn a_hardware_encoder_that_fails_gives_way_to_software_on_the_same_stream() {
    let mut world = World::live(options());
    world.source_fails("the driver hung");
    assert_eq!(world.take_log(), ["build H264High 1920x1080@60 sw"]);
    world.settle();
    assert_eq!(world.take_log(), ["replace source sw"]);
    world.engine(Event::Stats(stats(VideoCodec::H264High, false)));
    assert_eq!(world.take_told(), [live(options(), "H264High", false)]);
    // Every later source of this share is software, in the next session too.
    world.retune(ShareOptions {
        fps: 30,
        ..options()
    });
    assert_eq!(
        world.take_log(),
        ["build H264High 1920x1080@30 sw", "replace source sw"]
    );
    world.new_session();
    world.settle();
    assert!(
        world
            .take_log()
            .contains(&"build H264High 1920x1080@30 sw".into())
    );
    // The next share tries the hardware again.
    world.stop();
    world.start(desktop(options()));
    world.settle();
    assert!(
        world
            .take_log()
            .contains(&"build H264High 1920x1080@60 hw".into())
    );
}

#[test]
fn a_software_encoder_that_fails_ends_the_share_with_its_message() {
    let mut world = World::live(options());
    world.source_fails("the driver hung");
    world.settle();
    world.source_fails("out of memory");
    world.settle();
    assert_eq!(world.take_told(), [ended("out of memory"), OFF]);
    world.assert_clean("after both encoders");
}

#[test]
fn every_capture_is_opened_for_the_encoder_the_share_has_by_then() {
    let captures = |world: &mut World| {
        let mut log = world.take_log();
        log.retain(|line| line.starts_with("capture"));
        log
    };
    let mut world = World::new();
    world.share.set_limits(10_000, true);
    world.start(desktop(options()));
    world.settle();
    world.start(desktop(options()));
    world.settle();
    assert_eq!(
        captures(&mut world),
        [
            "capture desktop at 60 token none for sw",
            "capture desktop at 60 token none for sw"
        ]
    );

    let mut world = World::live(options());
    world.start(desktop(options()));
    world.settle();
    world.pass(2, VideoCodec::H264High, true);
    world.source_fails("the device is lost");
    world.settle();
    world.start(desktop(options()));
    world.settle();
    assert_eq!(
        captures(&mut world),
        [
            "capture desktop at 60 token none",
            "capture desktop at 60 token none for sw"
        ]
    );
}

#[test]
fn software_is_taken_at_once_without_a_hardware_encoder_or_when_it_does_not_open() {
    let mut world = World::new();
    world.media.hardware.clear();
    world.start(desktop(options()));
    world.settle();
    assert!(world.log.contains(&"build H264High 1920x1080@60 sw".into()));
    assert_eq!(
        world.take_told(),
        [STARTING, live(options(), "H264High", false)]
    );

    let mut world = World::new();
    world.media.builds_fail.push_back("no device".into());
    world.start(desktop(options()));
    world.settle();
    let builds: Vec<String> = world
        .take_log()
        .into_iter()
        .filter(|line| line.starts_with("build"))
        .collect();
    assert_eq!(
        builds,
        [
            "build H264High 1920x1080@60 hw",
            "build H264High 1920x1080@60 sw"
        ]
    );
    assert_eq!(
        world.take_told(),
        [STARTING, live(options(), "H264High", false)]
    );

    let mut world = World::new();
    world.share.set_limits(10_000, true);
    world.start(desktop(options()));
    world.settle();
    assert!(!world.log.iter().any(|line| line.ends_with("hw")));

    let mut world = World::new();
    world.media.builds_fail = ["no device".into(), "no library".into()].into();
    world.start(desktop(options()));
    world.settle();
    assert_eq!(world.take_told(), [STARTING, ended("no library"), OFF]);
    world.assert_clean("without any encoder");
}

#[test]
fn an_h264_encoder_that_does_not_open_for_its_first_frame_gives_way_to_software() {
    let mut world = World::live(options());
    let failed = |message: &str| Event::EncoderFailed {
        codec: VideoCodec::H264High,
        message: message.into(),
    };
    world.engine(failed("no profile"));
    world.settle();
    assert_eq!(
        world.take_log(),
        ["build H264High 1920x1080@60 sw", "replace source sw"]
    );
    world.engine(failed("no library"));
    world.settle();
    assert_eq!(world.take_told(), [ended("no library"), OFF]);
}

#[test]
fn an_av1_source_that_fails_goes_on_in_a_codec_software_makes() {
    let mut world = World::new();
    world.media.hardware.push(VideoCodec::Av1);
    world.start(desktop(av1()));
    world.settle();
    world.forget();
    world.source_fails("the driver hung");
    world.settle();
    assert_eq!(
        world.take_log(),
        [
            "set codec H264High",
            "build H264High 1920x1080@60 sw",
            "CreateSource Stream picture#2 in k1 for Stream",
            "start stream",
            "replace source sw",
        ]
    );
}

#[test]
fn a_failure_told_around_a_replacement_is_not_taken_for_the_new_sources() {
    let faster = ShareOptions {
        fps: 30,
        ..options()
    };
    let mut world = World::live(options());
    world.retune(faster.clone());
    world.take_log();
    // It may be the old source's: the same is built once more.
    world.source_fails("late");
    world.settle();
    assert_eq!(
        world.take_log(),
        ["build H264High 1920x1080@30 hw", "replace source hw"]
    );
    world.source_fails("again");
    assert_eq!(world.take_log(), ["build H264High 1920x1080@30 sw"]);

    // Once the new source has reported for a while, a failure is its own.
    let mut world = World::live(options());
    world.retune(faster);
    world.pass(2, VideoCodec::H264High, true);
    world.take_log();
    world.source_fails("the driver hung");
    assert_eq!(world.take_log(), ["build H264High 1920x1080@30 sw"]);
}

#[test]
fn a_source_that_ends_with_its_window_does_not_cost_the_hardware_encoder() {
    let mut world = World::live_window(options());
    // The engine tells it before the capture does.
    world.source_fails("the source ended");
    world.capture(CaptureNews::Ended);
    world.settle();
    world.take_log();
    let look = world.now;
    world.with(|share, cx| share.followed(look, Some("window:8:0".into()), cx));
    world.settle();
    assert!(
        world
            .take_log()
            .contains(&"build H264High 1920x1080@60 hw".into())
    );
    assert_eq!(world.media.sources.len(), 0);
}

// ─── What the session asks it ────────────────────────────────────

#[test]
fn the_limit_is_the_lower_of_the_persons_and_what_the_picture_is_worth() {
    let mut world = World::live(options());
    assert_eq!(world.share.limit_bps(), Some(10_000_000));
    world.share.set_limits(20_000, false);
    assert_eq!(world.share.limit_bps(), Some(20_000_000));
    world.share.set_limits(4_000, false);
    assert_eq!(world.share.limit_bps(), Some(4_000_000));
    world.with(|share, cx| share.set_cap(3_000_000, true, cx));
    assert_eq!(world.take_log(), ["cap 3000000"]);
    world.stop();
    assert_eq!(world.share.limit_bps(), None);
}

#[test]
fn an_engine_is_told_the_limit_of_that_moment_beside_the_cap() {
    let mut world = World::live(options());
    world.with(|share, cx| share.set_cap(3_000_000, true, cx));
    assert_eq!(world.media.capped, Some((3_000_000, 10_000_000, true)));
    world.share.set_limits(4_000, false);
    world.with(|share, cx| share.set_cap(3_000_000, true, cx));
    assert_eq!(world.media.capped, Some((3_000_000, 4_000_000, true)));
}

#[test]
fn news_of_what_was_let_go_of_and_answers_of_others_are_left_alone() {
    let mut world = World::live(options());
    let sender = world.share.sender().unwrap();
    let capture = world.share.run.as_ref().unwrap().capture.id;
    let other = world.matcher.sync().unwrap();
    let settled = Settled {
        ticket: other,
        request: "Sync",
        outcome: Outcome::Done,
    };
    assert!(!world.with(|share, cx| share.settled(&settled, cx)));
    world.settle();
    world.new_session();
    world.settle();
    world.forget();
    let closed = Event::Closed(CloseReason::Requested);
    world.with(|share, cx| share.input(ShareInput::Engine(sender, Box::new(closed)), cx));
    world.with(|share, cx| share.input(ShareInput::EngineLost(sender), cx));
    assert_eq!(world.take_log(), Vec::<String>::new());
    world.stop();
    world.settle();
    world.start(desktop(options()));
    world.settle();
    world.forget();
    world.with(|share, cx| share.input(ShareInput::Capture(capture, CaptureNews::Ended), cx));
    assert_eq!(world.take_log(), Vec::<String>::new());
    assert_eq!(world.take_told(), []);
}

#[test]
fn the_previews_sink_is_said_with_the_state() {
    let mut world = World::live(options());
    let sink = SinkId(1 << 32);
    world.with(|share, _| share.set_preview(Some(sink)));
    assert!(matches!(
        world.take_told()[..],
        [ShareEvent::State(ShareState::Live { preview: Some(shown), .. })] if shown == sink
    ));
}

#[test]
fn a_path_is_checked_at_once_when_the_network_comes_back() {
    let mut world = World::live(options());
    assert!(world.with(|share, cx| share.restart_path(cx)));
    assert_eq!(world.take_log(), ["RestartIce"]);
    assert!(!World::new().with(|share, cx| share.restart_path(cx)));
}

#[test]
fn a_request_the_event_socket_did_not_take_goes_out_again_in_its_place() {
    let mut world = World::live(options());
    world.events_up = false;
    world.new_session();
    let requests = world.share.take_requests();
    let frames: Vec<Value> = requests
        .iter()
        .map(|request| serde_json::from_str(&request.frame()).unwrap())
        .collect();
    assert_eq!(
        frames,
        [
            json!({ "op": 11, "data": { "stream_key": "k1" } }),
            json!({ "op": 8, "data": { "channel_id": "10" }, "nonce": "s-2" }),
        ]
    );
    for request in requests.into_iter().rev() {
        world.share.put_back(request);
    }
    world.events_up = true;
    world.settle();
    world.with(|share, cx| share.tick(cx));
    world.settle();
    assert!(matches!(world.share.shown, ShareState::Live { .. }));
    assert_eq!(world.share.stats().unwrap().codec, "H264High");
}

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

/// Hands over the oldest answer of a random one of the three that answer: only among each other
/// are a socket's messages, or the news of the media, in order.
fn random_step(world: &mut World, dice: &mut Dice) {
    let from = dice.roll(3);
    let next = world.inbox.iter().position(|news| {
        matches!(
            (news, from),
            (News::Node(_), 0) | (News::Event(_), 1) | (News::Media(_), 2)
        )
    });
    // The voice socket hands over nothing while it is down.
    if world.matcher.is_detached() && from == 0 {
        return;
    }
    if let Some(news) = next.and_then(|at| world.inbox.remove(at)) {
        world.inbox.push_front(news);
        world.step();
    }
}

fn random_turn(world: &mut World, dice: &mut Dice) {
    use pylon_voice_signal::VideoCodec as C;
    let all_options = [options(), with_sound(), av1()];
    let picked = all_options[dice.roll(3) as usize].clone();
    let shared = world.share.run.is_some();
    let sending = world.share.sender().is_some();
    match dice.roll(20) {
        0 => world.start(desktop(picked)),
        1 => world.stop(),
        2 => world.with(|share, cx| share.retune(picked, cx)),
        3 => {
            let paused = dice.roll(2) == 0;
            world.with(|share, cx| share.pause(paused, cx));
        }
        4 if sending => world.source_fails("failed"),
        5 if shared => world.capture(CaptureNews::Ended),
        6 if sending => world.engine(Event::Closed(CloseReason::Error)),
        7 if sending => world.engine(Event::AudioFailed {
            message: "failed".into(),
        }),
        8 => {
            let lists = [
                &[C::H264High, C::H264][..],
                &[C::H264],
                &[C::Vp8],
                &[C::Av1],
            ];
            let list = codecs(lists[dice.roll(4) as usize]);
            world.with(|share, cx| share.set_codecs(Some(&list), cx));
        }
        9 => {
            let epoch = (dice.roll(3) > 0).then_some(2);
            world.keys.epoch = epoch;
            world.with(|share, cx| share.sending_key(epoch.map(key), cx));
        }
        10 => world.new_session(),
        11 if !world.matcher.is_detached() => world.matcher.detach("cut"),
        11 | 12 if world.matcher.is_detached() => {
            world.matcher.resume().unwrap();
            world.with(|share, cx| share.tick(cx));
        }
        13 => world.events_up = !world.events_up,
        14 if sending => world.engine(Event::IceState(IceState::Disconnected)),
        15 => world.media.builds_fail.push_back("no encoder".into()),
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
            world.with(|share, cx| share.tick(cx));
        }
        18 => world.media.captures_run = !world.media.captures_run,
        _ => random_step(world, dice),
    }
}

#[test]
fn whatever_happens_in_whatever_order_a_stop_leaves_nothing() {
    let mut lived = 0;
    for seed in 1..=3_000 {
        let mut dice = Dice(u64::wrapping_mul(seed, 0x9e37_79b9_7f4a_7c15));
        let mut world = World::new();
        world.media.hardware.push(VideoCodec::Av1);
        world.start(desktop(options()));
        for _ in 0..dice.roll(60) {
            random_turn(&mut world, &mut dice);
            for _ in 0..dice.roll(4) {
                random_step(&mut world, &mut dice);
            }
            let live = matches!(world.share.shown, ShareState::Live { .. });
            lived += u32::from(live);
        }
        world.stop();
        world.server.refuses.clear();
        world.events_up = true;
        if world.matcher.is_detached() {
            world.matcher.resume().unwrap();
        }
        world.with(|share, cx| share.tick(cx));
        world.settle();
        world.now += SECOND * 2;
        world.with(|share, cx| share.tick(cx));
        world.settle();
        world.assert_clean(&format!("seed {seed}"));
    }
    assert!(lived > 1_000, "hardly a share was live: {lived}");
}

#[test]
fn whatever_happened_a_share_with_everything_working_again_is_live_or_said_to_be_over() {
    for seed in 1..=3_000 {
        let mut dice = Dice(u64::wrapping_mul(seed, 0xd1b5_4a32_d192_ed03));
        let mut world = World::new();
        world.media.hardware.push(VideoCodec::Av1);
        world.start(desktop(options()));
        for _ in 0..dice.roll(40) {
            random_turn(&mut world, &mut dice);
        }
        // All that a turn may have broken.
        world.server.refuses.clear();
        world.media.builds_fail.clear();
        world.events_up = true;
        world.keys.epoch = Some(3);
        if world.matcher.is_detached() {
            world.matcher.resume().unwrap();
        }
        world.with(|share, cx| share.set_codecs(None, cx));
        world.with(|share, cx| share.sending_key(Some(key(3)), cx));
        world.with(|share, cx| share.pause(false, cx));
        for _ in 0..8 {
            // Every capture asked for runs.
            let run = world.share.run.as_ref();
            let next = run.and_then(|run| run.next.as_ref());
            let waiting = [run.map(|run| &run.capture), next.map(|next| &next.capture)]
                .into_iter()
                .flatten()
                .find(|capture| capture.size.is_none())
                .map(|capture| capture.id);
            if let Some(id) = waiting {
                world.with(|share, cx| share.input(ready(id, "t"), cx));
            }
            world.settle();
            world.now += SECOND;
            if world.share.sender().is_some() {
                let started =
                    world.share.run.as_ref().and_then(|run| {
                        run.given.as_ref().map(|given| (given.codec, given.choice))
                    });
                match started {
                    Some((codec, choice)) => {
                        let stats = stats(codec, choice == EncoderChoice::Hardware);
                        world.engine(Event::Stats(stats));
                    }
                    None => world.engine(Event::Stats(Stats::default())),
                }
            }
            let restarting = world
                .share
                .run
                .as_ref()
                .is_some_and(|run| run.path.dead_since().is_some());
            if restarting && world.share.sender().is_some() {
                let outcome = IceRestartOutcome::Connected;
                world.engine(Event::Call(CallNews::IceRestart(outcome)));
            }
            world.with(|share, cx| share.tick(cx));
        }
        world.settle();
        let shown = &world.share.shown;
        let stage = world.share.run.as_ref().map(|run| run.stage);
        match stage {
            Some(_) => assert!(
                matches!(shown, ShareState::Live { paused: false, .. }),
                "seed {seed}: {stage:?} {:#?} {:?}",
                world.share,
                world.log
            ),
            None => assert_eq!(*shown, ShareState::Off, "seed {seed}"),
        }
    }
}

#[test]
fn a_source_that_ends_with_what_is_shared_does_not_cost_the_next_one_the_hardware_encoder() {
    let mut world = World::live(options());
    world.media.captures_run = false;
    world.start(desktop(options()));
    // The engine reports the source failure before the capture reports Ended.
    world.source_fails("the source ended");
    world.capture(CaptureNews::Ended);
    let id = world
        .share
        .run
        .as_ref()
        .unwrap()
        .next
        .as_ref()
        .unwrap()
        .capture
        .id;
    world.take_log();
    world.with(|share, cx| share.input(ready(id, "t"), cx));
    world.settle();
    let log = world.take_log();
    assert!(
        log.contains(&"build H264High 1920x1080@60 hw".into()),
        "{log:?}"
    );
}

#[test]
fn another_choice_while_the_followed_window_opens_leaves_no_capture_behind() {
    let mut world = World::on(Platform::Windows);
    world.media.captures_run = false;
    // A window closes before its capture gives a first frame; a replacement window is followed.
    world.start(window(7, options()));
    world.capture(CaptureNews::Ended);
    let look = world.now;
    world.with(|share, cx| share.followed(look, Some("window:8:0".into()), cx));
    // The user picks another window before the followed capture becomes ready.
    world.start(window(9, options()));
    assert_eq!(world.media.captures.len(), 1, "only window 9's capture");
    world.stop();
    world.settle();
    world.assert_clean("after the stop");
}
