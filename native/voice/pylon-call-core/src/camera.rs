// Our camera in the call: its state and its transport.
//
// From asked for to live, one after the other: the camera opens, the node makes a send transport,
// an engine with two layers opens on it and connects, the node takes the picture's source, the
// engine starts on the camera's pictures, and with the first encoded one the camera is live.
//
// It is built as the share is (share/mod.rs), without a lease, sound or a choice of codecs. What
// lives on its own is the opened camera and the engine: another camera, one opened again after a
// pause and a source that failed are another source on the same engine, and a new voice session or
// a path lost for good is another engine on the same camera. The camera is open only while its
// pictures are wanted: a paused one is closed, so that its light goes out.
//
// The node may refuse two layers. It then gets the large one alone, asked for once more; so does a
// camera too small to be worth two.
//
// No I/O, no clock and no wait: callers hand in the time, the voice socket's matcher and what
// happened; what to do comes out through `CameraMedia` and the matcher. Every entry ends in
// `drive`, which does whatever can be done now. What cannot go out while no voice socket carries
// the session waits for one, the closes too, so that a camera stopped then still leaves nothing
// behind on the node.

pub mod live;
#[cfg(test)]
mod tests;

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use pylon_call_api::{Notice, ShareState, SinkId, VideoSource};
use pylon_media::{
    CallNews, E2eeParams, Event, LayerCaps, OpenParams, Opened, SourceBinding, Stats, VideoCodec,
    VideoParams, video::camera,
};
use pylon_voice_e2ee::{EngineId, EngineKeyError, SendingKey};
use pylon_voice_signal::{
    ChannelCodecs, Create, Direction, ErrorCode, LocalId, Outcome, RemoteTransportParameters,
    Request, RequestMatcher, ServerMessage, Settled, Snowflake, SourceType, Ticket,
};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::{
    CallEvent,
    allocator::{CAMERA_LARGE_MIN_BPS, CAMERA_SMALL_BPS},
    emit,
    media::path_line,
    path::{Flow, PathWatch, restart_settled},
    share::{
        plan,
        source::{SenderId, ShareKeys},
    },
    transports::{SlotState, TransportBudget, TransportSlot},
};

/// The picture's binding in the frame AAD.
const WEBCAM_TAG: u8 = 2;

/// Both layers at the least the large one is worth sending at. The engine opens with this as its
/// start and its maximum, so that nothing starts above what the upload's division gives a camera
/// that has no estimate yet.
const START_BPS: u64 = CAMERA_SMALL_BPS + CAMERA_LARGE_MIN_BPS;

/// A camera with a side under this sends one layer: a quarter of it each way is no picture.
const TWO_LAYERS_FROM: (u32, u32) = (640, 360);

/// How long a camera may take to give its first picture.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// A connected engine reports every second. None for this long is an engine that hangs.
const STATS_LIMIT: Duration = Duration::from_secs(5);
/// How often a camera is published anew on its own within `ANEW_WITHIN` before it ends.
const ANEW_MOST: usize = 2;
const ANEW_WITHIN: Duration = Duration::from_secs(60);
/// How long an engine's close is waited for before it is left behind.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
/// The node closes a camera's source just before it says that we are in another channel, so why it
/// closed is told only when no such news came for this long.
const MOVE_NEWS_WITHIN: Duration = Duration::from_secs(1);
/// Statistics after a source was replaced during which a failure may still be the old one's: the
/// news does not say whose it is, and can be on its way while the new one is put in.
const IN_DOUBT: u8 = 2;

/// The name of the drawn camera of the tests.
const SYNTHETIC: &str = "synthetic";

/// One opened camera. A number is never given again; news under one let go of is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CameraId(pub u64);

/// Which camera is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraDevice {
    /// The first the system lists.
    Default,
    Named(String),
    /// The drawn one of the tests: no device.
    Synthetic,
}

impl CameraDevice {
    /// What the setting means. The drawn camera only with `tests`.
    fn of(setting: Option<&str>, tests: bool) -> Result<Self, String> {
        match setting {
            None => Ok(CameraDevice::Default),
            Some(SYNTHETIC) if tests => Ok(CameraDevice::Synthetic),
            Some(SYNTHETIC) => Err("test sources are not allowed here".into()),
            Some(id) => Ok(CameraDevice::Named(id.to_owned())),
        }
    }
}

/// What an opened camera tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceNews {
    /// Pictures of this size come.
    Ready { width: u32, height: u32 },
    /// The request resolved to the physical device already open or opening under this id.
    SameAs(CameraId),
    /// It did not open, went away or failed.
    Ended(String),
}

impl From<camera::CameraEvent> for DeviceNews {
    fn from(event: camera::CameraEvent) -> Self {
        match event {
            camera::CameraEvent::Ready { width, height, .. } => DeviceNews::Ready { width, height },
            camera::CameraEvent::Ended(reason) => DeviceNews::Ended(reason),
        }
    }
}

/// What the opened cameras and the engines tell the camera.
#[derive(Debug)]
pub enum CameraInput {
    Device(CameraId, DeviceNews),
    Engine(SenderId, Box<Event>),
    /// The engine's events ended without its `Closed`: it panicked.
    EngineLost(SenderId),
    /// The close asked for is done.
    EngineClosed(SenderId),
}

/// The cameras and engines. Nothing here waits: what takes time runs off the call's task and comes
/// back as a `CameraInput`. An engine that has stopped answers with an error and says so in its
/// events, so an error of an order that cannot be refused otherwise needs no answer of its own.
///
/// An opened camera outlives the sources over it. For a moment it may have two, the first of an
/// engine that is closing.
pub trait CameraMedia {
    /// Opens a camera; `CameraInput::Device` tells the rest. An error when it cannot even start.
    fn open_camera(&mut self, id: CameraId, device: &CameraDevice) -> Result<(), String>;
    /// Closes the device, one still opening too. A source over it ends; the
    /// `CallNews::SourceFailed` that follows is expected.
    fn close_camera(&mut self, id: CameraId);

    /// `pylon_media::open_in_call` with two layers. Its events come as `CameraInput::Engine`.
    fn open_engine(&mut self, id: SenderId, params: OpenParams) -> Result<Opened, String>;
    /// `Engine::single_layer`: the RTP parameters of the large layer alone.
    fn single_layer(&mut self, id: SenderId) -> Result<Value, String>;
    /// `Engine::start` with a source over an open camera. One that cannot be made is told as
    /// `CallNews::SourceFailed`.
    fn start(&mut self, id: SenderId, camera: CameraId) -> Result<(), String>;
    /// `Engine::replace_source` with one; as for `start`.
    fn replace_source(&mut self, id: SenderId, camera: CameraId) -> Result<(), String>;
    fn set_key(&mut self, id: SenderId, key: &SendingKey) -> Result<(), String>;
    fn set_layers(&mut self, id: SenderId, caps: LayerCaps) -> Result<(), String>;
    fn set_paused(&mut self, id: SenderId, paused: bool) -> Result<(), String>;
    fn request_key_frame(&mut self, id: SenderId) -> Result<(), String>;
    /// `Engine::restart_ice` within `ICE_RESTART_LIMIT`.
    fn restart_ice(&mut self, id: SenderId, ice_parameters: &Value) -> Result<(), String>;
    /// Closes an engine off the task, since that waits for its threads;
    /// `CameraInput::EngineClosed` tells when it is done.
    fn close_engine(&mut self, id: SenderId);
}

/// What the camera works with at each entry.
pub struct Cx<'a> {
    pub now: Instant,
    pub matcher: &'a mut RequestMatcher,
    pub budget: &'a mut TransportBudget,
    pub keys: &'a mut dyn ShareKeys,
    pub media: &'a mut dyn CameraMedia,
}

impl Cx<'_> {
    /// Whether a socket carries the ready session: requests go out.
    fn attached(&self) -> bool {
        self.matcher.is_ready() && !self.matcher.is_detached()
    }
}

/// What the interface is told.
#[derive(Debug, Clone, PartialEq)]
pub enum CameraEvent {
    State(ShareState),
    Notice(Notice),
}

impl From<CameraEvent> for CallEvent {
    fn from(event: CameraEvent) -> Self {
        match event {
            CameraEvent::State(state) => CallEvent::Camera(state),
            CameraEvent::Notice(notice) => CallEvent::Notice(notice),
        }
    }
}

/// How far the camera is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The device opens.
    Opening,
    /// The transport: to ask for once its slot is free, asked for.
    Creating(Option<Ticket>),
    /// The engine: to open once there is a key, opened and its transport connecting.
    Connecting(Option<Ticket>),
    /// The node is asked for the picture's source.
    Publishing,
    /// The node has it; no picture is encoded yet.
    Starting,
    Live,
}

/// An opened camera.
#[derive(Debug)]
struct Device {
    id: CameraId,
    device: CameraDevice,
    /// When it is given up unless it gives pictures by then.
    until: Option<Instant>,
    /// The size of its pictures, once they come.
    size: Option<(u32, u32)>,
}

/// Our source on the node, with the pause the node has for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Node {
    #[default]
    None,
    /// CreateSource sent.
    Asked(Ticket),
    Live {
        node: LocalId,
        paused: bool,
    },
}

/// The engine on the transport.
#[derive(Debug)]
struct Sender {
    id: SenderId,
    kid: EngineId,
    rtp_parameters: Value,
    one_layer: bool,
    started: bool,
    paused: bool,
    /// When its next statistics are overdue, once it connected.
    stats_due: Option<Instant>,
    /// The fatal error it told before it stopped.
    error: Option<String>,
}

/// What is encoded, from the engine's statistics.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Picture {
    codec: &'static str,
    hardware: bool,
    width: u32,
    height: u32,
}

/// The camera there is.
#[derive(Debug)]
struct Run {
    stage: Stage,
    /// The device this camera is taken from whenever it opens.
    wants: CameraDevice,
    /// `None` while paused.
    device: Option<Device>,
    /// What takes the running one's place once it gives pictures.
    next: Option<Device>,
    /// Why `device` is of no use any more, while `next` may still take its place.
    broken: Option<String>,
    /// The camera the engine's source takes its pictures from, unless that was closed.
    given: Option<CameraId>,
    /// The engine's source ended.
    dead: bool,
    in_doubt: u8,
    transport: Option<(LocalId, Value)>,
    path: PathWatch,
    sender: Option<Sender>,
    node: Node,
    paused: bool,
    /// The last one known, which a paused camera keeps.
    picture: Option<Picture>,
    stats: Option<Stats>,
    /// When it was published anew on its own.
    anew: Vec<Instant>,
}

/// An engine being closed, whose key id goes back once it is.
#[derive(Debug)]
struct Closing {
    sender: SenderId,
    kid: EngineId,
    until: Instant,
}

/// What the node is still to be told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owed {
    Close(LocalId),
    CloseTransport(LocalId),
}

/// What of a camera's on the node is closed with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnNode {
    All,
    /// The node closed the source itself.
    Transport,
    /// The session is gone and everything with it.
    Nothing,
}

/// Our camera, for the whole stay in the call.
#[derive(Debug)]
pub struct Camera {
    /// `VideoSettings::camera_device`.
    device: Option<String>,
    /// Whether the drawn camera is taken.
    test_sources: bool,
    channel: Option<Snowflake>,
    router_capabilities: Option<Value>,
    codecs: Option<ChannelCodecs>,
    key: Option<SendingKey>,
    media_ready: bool,
    leaving: bool,
    preview: Option<SinkId>,
    /// The last number given to a camera or an engine.
    numbers: u64,
    run: Option<Run>,
    closing: Vec<Closing>,
    owed: Vec<Owed>,
    /// The CreateTransport of a camera that ended before its answer: what it makes is closed.
    orphan: Option<Ticket>,
    /// The CloseTransport under way.
    transport_close: Option<Ticket>,
    /// Requests of ours whose answer changes nothing any more.
    spent: HashSet<Ticket>,
    shown: ShareState,
    /// Why the camera ended, told at this time unless we turn out to have moved.
    held: Option<(Instant, Notice)>,
    out: Vec<CameraEvent>,
    /// Something changed that an earlier step of `drive` acts on.
    turn_again: bool,
}

fn camera_ended(reason: impl Into<String>) -> Notice {
    Notice::ShareEnded {
        source: VideoSource::Camera,
        reason: Some(reason.into()),
    }
}

fn camera_unchanged(reason: impl Into<String>) -> CameraEvent {
    CameraEvent::Notice(Notice::ShareUnchanged {
        source: VideoSource::Camera,
        reason: reason.into(),
    })
}

/// An order to an engine that only a stopped one refuses, which its own events tell.
fn told(what: &str, result: Result<(), String>) {
    if let Err(error) = result {
        debug!("the camera's engine did not take {what}: {error}");
    }
}

impl Camera {
    pub fn new(device: Option<String>, test_sources: bool) -> Self {
        Self {
            device,
            test_sources,
            channel: None,
            router_capabilities: None,
            codecs: None,
            key: None,
            media_ready: false,
            leaving: false,
            preview: None,
            numbers: 0,
            run: None,
            closing: Vec::new(),
            owed: Vec::new(),
            orphan: None,
            transport_close: None,
            spent: HashSet::new(),
            shown: ShareState::Off,
            held: None,
            out: Vec::new(),
            turn_again: false,
        }
    }

    // ─── What is asked of it ─────────────────────────────────────

    /// Sends the camera of the settings. Nothing while one is sent.
    pub fn start(&mut self, cx: &mut Cx<'_>) {
        if self.leaving || self.run.is_some() {
            return;
        }
        if let Err(reason) = self.start_first(cx) {
            warn!(reason, "the camera does not start");
            self.out.push(CameraEvent::Notice(camera_ended(reason)));
        }
        self.drive(cx);
    }

    fn start_first(&mut self, cx: &mut Cx<'_>) -> Result<(), String> {
        let wants = CameraDevice::of(self.device.as_deref(), self.test_sources)?;
        if self.channel.is_none() || !cx.matcher.is_ready() {
            return Err("not connected to the call".into());
        }
        if !self.media_ready || self.key.is_none() {
            return Err("the call's encryption is not ready yet".into());
        }
        self.check_codec()?;
        let device = self.open(wants.clone(), cx)?;
        self.held = None;
        self.run = Some(Run {
            stage: Stage::Opening,
            wants,
            device: Some(device),
            next: None,
            broken: None,
            given: None,
            dead: false,
            in_doubt: 0,
            transport: None,
            path: PathWatch::default(),
            sender: None,
            node: Node::None,
            paused: false,
            picture: None,
            stats: None,
            anew: Vec::new(),
        });
        Ok(())
    }

    /// Both layers are Baseline H264: no other codec does.
    fn check_codec(&self) -> Result<(), String> {
        if plan::allowed(self.codecs.as_ref(), VideoCodec::H264) {
            Ok(())
        } else {
            Err("this channel does not take H264, which a camera is sent in".into())
        }
    }

    fn open(&mut self, device: CameraDevice, cx: &mut Cx<'_>) -> Result<Device, String> {
        let id = CameraId(self.number());
        cx.media.open_camera(id, &device)?;
        Ok(Device {
            id,
            device,
            until: Some(cx.now + OPEN_LIMIT),
            size: None,
        })
    }

    /// `VideoSettings::camera_device`. A running camera changes to it once it gives pictures; if
    /// it never does, the old one stays.
    pub fn set_device(&mut self, device: Option<String>, cx: &mut Cx<'_>) {
        if self.device == device {
            return;
        }
        self.device = device;
        if self.run.is_some() && !self.leaving {
            match CameraDevice::of(self.device.as_deref(), self.test_sources) {
                Ok(wants) => self.change_to(wants, cx),
                Err(reason) => {
                    warn!(reason, "the camera stays as it is");
                    self.out.push(camera_unchanged(reason));
                }
            }
        }
        self.drive(cx);
    }

    fn change_to(&mut self, wants: CameraDevice, cx: &mut Cx<'_>) {
        self.drop_next(cx);
        let Some(run) = &mut self.run else {
            return;
        };
        run.wants = wants.clone();
        let Some(device) = &run.device else {
            // Paused: opened when it goes on.
            return;
        };
        if device.device == wants {
            if let Some(reason) = run.broken.take() {
                self.end(Some(reason), cx);
            }
            return;
        }
        if run.stage == Stage::Opening {
            // Nothing runs on it yet: `drive` opens the other.
            cx.media.close_camera(device.id);
            run.device = None;
            return;
        }
        match self.open(wants, cx) {
            Ok(device) => {
                if let Some(run) = &mut self.run {
                    run.next = Some(device);
                }
            }
            Err(reason) => self.give_up_next(&reason, cx),
        }
    }

    pub fn pause(&mut self, paused: bool, cx: &mut Cx<'_>) {
        if let Some(run) = &mut self.run {
            run.paused = paused;
        }
        self.drive(cx);
    }

    pub fn stop(&mut self, cx: &mut Cx<'_>) {
        self.end(None, cx);
        self.drive(cx);
    }

    /// The camera's part of the uplink.
    pub fn set_caps(&mut self, caps: LayerCaps, cx: &mut Cx<'_>) {
        if let Some(sender) = self.sender() {
            told("its caps", cx.media.set_layers(sender, caps));
        }
    }

    /// The sink our own preview is shown as, or no longer: said with the camera's state.
    pub fn set_preview(&mut self, preview: Option<SinkId>) {
        self.preview = preview;
        self.say();
    }

    // ─── What it is told ─────────────────────────────────────────

    pub fn set_router_capabilities(&mut self, capabilities: Value, cx: &mut Cx<'_>) {
        self.router_capabilities = Some(capabilities);
        self.drive(cx);
    }

    /// The channel we are in, as confirmed: another one than before ends the camera. The node has
    /// closed its source by then, not its transport.
    pub fn set_channel(&mut self, channel: &Snowflake, cx: &mut Cx<'_>) {
        if self.channel.as_ref() == Some(channel) {
            return;
        }
        let moved = self.channel.replace(channel.clone()).is_some();
        if moved {
            self.codecs = None;
            self.held = None;
            if let Some(run) = self.run.take() {
                info!("we moved: the camera ends");
                self.unpublish(run, OnNode::Transport, true, cx);
            }
        }
        self.drive(cx);
    }

    /// The channel's codecs, from a snapshot or `Codecs`. A camera the node has goes on without
    /// H264 among them: whoever cannot decode it cannot watch it.
    pub fn set_codecs(&mut self, codecs: Option<&ChannelCodecs>, cx: &mut Cx<'_>) {
        self.codecs = codecs.cloned();
        self.drive(cx);
    }

    /// Our sending key changed: the engine seals with it from its next frame on, and is paused
    /// without one.
    pub fn sending_key(&mut self, key: Option<SendingKey>, cx: &mut Cx<'_>) {
        self.key = key;
        if let (Some(sender), Some(key)) = (self.sender(), &self.key) {
            told("its key", cx.media.set_key(sender, key));
        }
        self.drive(cx);
    }

    pub fn media_ready(&mut self, ready: bool, cx: &mut Cx<'_>) {
        self.media_ready = ready;
        self.drive(cx);
    }

    /// Frames are sealed under a new key: viewers need a key frame.
    pub fn send_key_frame(&mut self, cx: &mut Cx<'_>) {
        if let Some(sender) = self.sender() {
            told("a key frame", cx.media.request_key_frame(sender));
        }
    }

    /// The voice session is over and its matcher closed: the engine goes, the device stays, and
    /// the camera is published anew in the next session.
    pub fn session_ended(&mut self, cx: &mut Cx<'_>) {
        self.router_capabilities = None;
        self.codecs = None;
        self.owed.clear();
        self.spent.clear();
        self.orphan = None;
        self.transport_close = None;
        if let Some(run) = self.run.take() {
            self.run = Some(self.republish(run, OnNode::Nothing, cx));
        }
        self.drive(cx);
    }

    /// The network or the system came back: the path is checked at once. Whether there is one.
    pub fn restart_path(&mut self, cx: &mut Cx<'_>) -> bool {
        let restarted = self
            .run
            .as_mut()
            .is_some_and(|run| run.path.request_restart_now(cx.now));
        self.drive(cx);
        restarted
    }

    /// `Closed`: our nodes the node closed.
    pub fn closed(&mut self, nodes: &[LocalId], cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if matches!(run.node, Node::Live { node, .. } if nodes.contains(&node)) {
            run.node = Node::None;
            self.end(None, cx);
            let notice = camera_ended("the server ended the camera");
            self.held = Some((cx.now + MOVE_NEWS_WITHIN, notice));
        }
        self.drive(cx);
    }

    /// News of a device or an engine.
    pub fn input(&mut self, input: CameraInput, cx: &mut Cx<'_>) {
        match input {
            CameraInput::Device(id, news) => self.device_news(id, news, cx),
            CameraInput::Engine(id, event) if self.sender() == Some(id) => {
                self.engine_event(*event, cx);
            }
            CameraInput::EngineLost(id) if self.sender() == Some(id) => self.engine_gone(cx),
            CameraInput::EngineClosed(id) => self.release(|closing| closing.sender == id, cx),
            // Of an engine being closed.
            CameraInput::Engine(..) | CameraInput::EngineLost(_) => {}
        }
        self.drive(cx);
    }

    fn device_news(&mut self, id: CameraId, news: DeviceNews, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let is = |device: &Device| device.id == id;
        let is_current = run.device.as_ref().is_some_and(is);
        let is_next = !is_current && run.next.as_ref().is_some_and(is);
        if !is_current && !is_next {
            return;
        }
        match news {
            DeviceNews::Ready { width, height } => {
                info!(width, height, "the camera gives pictures");
                let device = if is_current {
                    run.device.as_mut()
                } else {
                    run.next.as_mut()
                }
                .unwrap();
                device.size = Some((width, height));
                device.until = None;
                if is_current && run.stage == Stage::Opening {
                    run.stage = Stage::Creating(None);
                }
            }
            DeviceNews::SameAs(existing_id) => self.same_device(id, is_current, existing_id, cx),
            DeviceNews::Ended(reason) if is_current => self.broke(reason, cx),
            DeviceNews::Ended(reason) => self.give_up_next(&reason, cx),
        }
    }

    /// `id` resolved to the physical device already held by `existing_id`: keep the existing one
    /// and drop the placeholder.
    fn same_device(
        &mut self,
        id: CameraId,
        is_current: bool,
        existing_id: CameraId,
        cx: &mut Cx<'_>,
    ) {
        let Some(run) = &mut self.run else {
            return;
        };
        if !is_current {
            let Some(next) = run.next.take() else {
                return;
            };
            debug_assert_eq!(next.id, id);
            cx.media.close_camera(next.id);
            if let Some(cur) = &mut run.device
                && cur.id == existing_id
            {
                info!("the chosen camera is the one already open: keeping it");
                cur.device = next.device;
                if let Some(reason) = run.broken.take() {
                    self.end(Some(reason), cx);
                }
            } else if let Some(cur) = &run.device {
                run.wants = cur.device.clone();
                if let Some(reason) = run.broken.take() {
                    self.end(Some(reason), cx);
                }
            }
            return;
        }
        // `id` is `run.device`: it was still opening when `run.next` claimed the same physical
        // device first, or `existing_id` was closed in the meantime.
        let Some(old) = run.device.take() else {
            return;
        };
        debug_assert_eq!(old.id, id);
        cx.media.close_camera(old.id);
        if run.next.is_some() {
            run.device = run.next.take();
            run.broken = None;
        }
    }

    /// Nothing more comes from the running device. Another one under way may still take its place.
    fn broke(&mut self, reason: String, cx: &mut Cx<'_>) {
        match &mut self.run {
            Some(run) if run.next.is_some() => {
                info!(reason, "the camera failed while another one opens");
                if let Some(device) = &mut run.device {
                    device.until = None;
                }
                run.broken = Some(reason);
            }
            _ => self.end(Some(reason), cx),
        }
    }

    /// The device that was to take the running one's place does not.
    fn give_up_next(&mut self, reason: &str, cx: &mut Cx<'_>) {
        self.drop_next(cx);
        let Some(run) = &mut self.run else {
            return;
        };
        if let Some(device) = &run.device {
            run.wants = device.device.clone();
        }
        match run.broken.take() {
            Some(broken) => self.end(Some(broken), cx),
            None => {
                warn!(reason, "the other camera does not open: this one stays");
                self.out.push(camera_unchanged(reason));
            }
        }
    }

    fn drop_next(&mut self, cx: &mut Cx<'_>) {
        if let Some(next) = self.run.as_mut().and_then(|run| run.next.take()) {
            cx.media.close_camera(next.id);
        }
    }

    fn engine_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let Some(sender) = &mut run.sender else {
            return;
        };
        let now = cx.now;
        let change = match event {
            Event::Stats(stats) => {
                sender.stats_due = Some(now + STATS_LIMIT);
                run.in_doubt = run.in_doubt.saturating_sub(1);
                if run.given.is_some()
                    && let (Some(width), Some(height)) = (stats.encoded_width, stats.encoded_height)
                {
                    run.picture = Some(Picture {
                        codec: stats.codec,
                        hardware: stats.hardware.unwrap_or(false),
                        width,
                        height,
                    });
                    if run.stage == Stage::Starting {
                        info!("the camera is live");
                        run.stage = Stage::Live;
                    }
                }
                run.stats = Some(stats);
                None
            }
            Event::Connected => {
                sender.stats_due = Some(now + STATS_LIMIT);
                run.path.connected();
                None
            }
            Event::IceState(state) => run.path.ice(state, now),
            Event::Call(CallNews::IceRestart(outcome)) => {
                info!(?outcome, "the camera's ICE restart ended");
                run.path.restart_ended(&outcome, now)
            }
            Event::Call(CallNews::RouteLost(lost)) => {
                run.path.route_lost(lost.error, lost.address_gone, now)
            }
            Event::Call(CallNews::SourceFailed { message }) => {
                self.source_failed(message, cx);
                None
            }
            Event::EncoderFailed { message, .. } => {
                self.broke(message, cx);
                None
            }
            Event::Error { message, fatal } => {
                warn!(fatal, "the camera's engine: {message}");
                if fatal {
                    sender.error = Some(message);
                }
                None
            }
            Event::Closed(reason) => {
                warn!(?reason, "the camera's engine stopped");
                self.engine_gone(cx);
                None
            }
            Event::AudioFailed { .. } | Event::KeyFrameRequest(_) => None,
        };
        if let (Some(change), Some(run)) = (change, &self.run) {
            let transport = run.transport.as_ref().map(|(transport, _)| *transport);
            emit(path_line("Camera", transport, &change));
        }
    }

    fn source_failed(&mut self, reason: String, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        run.dead = true;
        if run.given.is_none() {
            // Its device was closed for the pause.
            return;
        }
        if run.in_doubt > 0 {
            info!(
                reason,
                "a source failed around its replacement: making it once more"
            );
            run.in_doubt = 0;
            return;
        }
        self.broke(reason, cx);
    }

    fn engine_gone(&mut self, cx: &mut Cx<'_>) {
        let error = self
            .run
            .as_mut()
            .and_then(|run| run.sender.as_mut())
            .and_then(|sender| sender.error.take());
        self.publish_anew(
            &error.unwrap_or_else(|| "the camera's transport stopped".into()),
            cx,
        );
    }

    // ─── Requests that came back ─────────────────────────────────

    /// A settled request: false when it is not the camera's. Nothing of it ends the voice session.
    pub fn settled(&mut self, settled: &Settled, cx: &mut Cx<'_>) -> bool {
        let taken = self.take_settled(settled, cx);
        if taken {
            self.drive(cx);
        }
        taken
    }

    fn take_settled(&mut self, settled: &Settled, cx: &mut Cx<'_>) -> bool {
        let Settled {
            ticket, outcome, ..
        } = settled;
        let ticket = *ticket;
        // The session is being torn down, which `session_ended` tells.
        if matches!(outcome, Outcome::Closed(_)) {
            return false;
        }
        if self.spent.remove(&ticket) {
            return true;
        }
        if self.orphan == Some(ticket) {
            self.orphan = None;
            match outcome {
                Outcome::Answered(ServerMessage::Transport { transport, .. }) => {
                    cx.budget.mark_created(TransportSlot::Camera, *transport);
                    self.close_transport(*transport, cx);
                }
                _ => cx.budget.create_failed(TransportSlot::Camera),
            }
            return true;
        }
        if self.transport_close == Some(ticket) {
            self.transport_close = None;
            let state = cx.budget.state(TransportSlot::Camera);
            if matches!(state, SlotState::Closing { ticket: Some(t), .. } if t == ticket) {
                cx.budget.mark_closed(TransportSlot::Camera);
            }
            return true;
        }
        let Some(run) = &mut self.run else {
            return false;
        };
        if run.path.is_restart(ticket) {
            let sender = run.sender.as_ref().map(|sender| sender.id);
            restart_settled(&mut run.path, outcome, |ice| {
                let sender = sender.ok_or("the camera has no engine")?;
                cx.media.restart_ice(sender, ice)
            });
        } else if run.stage == Stage::Creating(Some(ticket)) {
            match outcome {
                Outcome::Answered(ServerMessage::Transport {
                    transport,
                    parameters,
                }) => {
                    cx.budget.mark_created(TransportSlot::Camera, *transport);
                    run.transport = Some((*transport, parameters.clone()));
                    run.stage = Stage::Connecting(None);
                }
                failed => {
                    cx.budget.create_failed(TransportSlot::Camera);
                    run.stage = Stage::Creating(None);
                    self.refused("the camera's transport", failed, cx);
                }
            }
        } else if run.stage == Stage::Connecting(Some(ticket)) {
            match outcome {
                Outcome::Answered(ServerMessage::TransportConnected { .. }) => {
                    run.stage = Stage::Publishing;
                }
                failed => self.refused("the camera's transport", failed, cx),
            }
        } else if run.node == Node::Asked(ticket) {
            self.source_answered(outcome, cx);
        } else {
            return false;
        }
        true
    }

    /// A request the camera cannot do without failed.
    fn refused(&mut self, what: &str, outcome: &Outcome, cx: &mut Cx<'_>) {
        let reason = match outcome {
            Outcome::Failed(error) => format!("{what}: {error}"),
            other => format!("{what}: {other:?}"),
        };
        self.end(Some(reason), cx);
    }

    fn source_answered(&mut self, outcome: &Outcome, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let Some(sender) = &mut run.sender else {
            return;
        };
        run.node = Node::None;
        match outcome {
            Outcome::Answered(ServerMessage::Source { node, .. }) => {
                run.node = Node::Live {
                    node: *node,
                    paused: false,
                };
                run.stage = Stage::Starting;
                info!(source = %node, one_layer = sender.one_layer, "the node has the camera");
            }
            Outcome::Failed(error)
                if error.error.code == ErrorCode::InvalidArgument && !sender.one_layer =>
            {
                // The code does not say what is wrong with the parameters. If it was not the
                // layers, the second refusal says it.
                warn!(%error, "the node does not take the camera's two layers");
                if let Err(error) = self.one_layer_from_now(cx) {
                    self.end(Some(format!("the camera's engine: {error}")), cx);
                }
            }
            failed => self.refused("the camera's source", failed, cx),
        }
    }

    /// The engine sends the large layer alone from here on.
    fn one_layer_from_now(&mut self, cx: &mut Cx<'_>) -> Result<(), String> {
        if let Some(sender) = self.run.as_mut().and_then(|run| run.sender.as_mut())
            && !sender.one_layer
        {
            sender.rtp_parameters = cx.media.single_layer(sender.id)?;
            sender.one_layer = true;
        }
        Ok(())
    }

    // ─── Doing what can be done now ──────────────────────────────

    fn drive(&mut self, cx: &mut Cx<'_>) {
        loop {
            self.turn_again = false;
            self.pay(cx);
            self.settle_path(cx);
            // The engine before the device: nothing is sent once it goes.
            self.settle_pause(cx);
            self.settle_device(cx);
            self.settle_next(cx);
            self.advance(cx);
            self.settle_node(cx);
            self.settle_source(cx);
            if !self.turn_again {
                break;
            }
        }
        self.pay(cx);
        self.say();
    }

    /// Tells the node what it is still owed.
    fn pay(&mut self, cx: &mut Cx<'_>) {
        if !cx.attached() {
            return;
        }
        for owed in std::mem::take(&mut self.owed) {
            match owed {
                Owed::Close(node) => {
                    if let Err(error) = cx.matcher.notify(Request::Close { node }) {
                        debug!(%node, "Close not sent: {error}");
                    }
                }
                Owed::CloseTransport(transport) => {
                    match cx.matcher.request(Request::CloseTransport { transport }) {
                        Ok(ticket) => {
                            cx.budget.begin_close(TransportSlot::Camera, Some(ticket));
                            self.transport_close = Some(ticket);
                        }
                        Err(error) => debug!(%transport, "CloseTransport not sent: {error}"),
                    }
                }
            }
        }
    }

    /// The transport's slot is taken until the node says it is closed.
    fn close_transport(&mut self, transport: LocalId, cx: &mut Cx<'_>) {
        cx.budget.begin_close(TransportSlot::Camera, None);
        self.owed.push(Owed::CloseTransport(transport));
    }

    /// Restarts ICE on a dead path; a path lost for good is another transport.
    fn settle_path(&mut self, cx: &mut Cx<'_>) {
        let attached = cx.attached();
        let Some(run) = &mut self.run else {
            return;
        };
        let Some((transport, _)) = &run.transport else {
            return;
        };
        if run.path.wants_restart(attached) {
            let transport = *transport;
            match cx.matcher.request(Request::RestartIce { transport }) {
                Ok(ticket) => {
                    info!(%transport, "the camera's path is dead: restarting ICE");
                    run.path.asked(ticket);
                }
                Err(error) => run.path.refused(format!("RestartIce not sent: {error}")),
            }
        }
        if let Some(loss) = run.path.lost(cx.now) {
            let reason = loss.as_str();
            emit(json!({
                "event": "media_path_lost",
                "direction": "Camera",
                "reason": reason,
                "detail": loss.detail(),
            }));
            self.publish_anew(&format!("the camera's path is lost ({reason})"), cx);
        }
    }

    /// The person's pause goes to the node, which tells the viewers; the engine is paused for it
    /// too, and whenever there is no key to send under.
    fn settle_pause(&mut self, cx: &mut Cx<'_>) {
        if let Some(run) = &mut self.run
            && cx.attached()
            && let Node::Live { node, paused } = &mut run.node
            && *paused != run.paused
        {
            let request = Request::SetSourcePaused {
                node: *node,
                paused: run.paused,
            };
            match cx.matcher.notify(request) {
                Ok(()) => *paused = run.paused,
                Err(error) => debug!("SetSourcePaused not sent: {error}"),
            }
        }
        self.settle_engine_pause(cx);
    }

    fn settle_engine_pause(&mut self, cx: &mut Cx<'_>) {
        let keyed = self.key.is_some() && self.media_ready;
        if let Some(run) = &mut self.run
            && let Some(sender) = &mut run.sender
        {
            let pause = run.paused || !keyed || self.leaving;
            if sender.paused != pause {
                sender.paused = pause;
                told("its pause", cx.media.set_paused(sender.id, pause));
            }
        }
    }

    /// Closes the device for a pause and opens it again after. A camera paused before its first
    /// picture gets that far first: its size is known only then.
    fn settle_device(&mut self, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if self.leaving {
            return;
        }
        if run.paused && run.picture.is_some() {
            for device in [run.device.take(), run.next.take()].into_iter().flatten() {
                cx.media.close_camera(device.id);
            }
            run.given = None;
            run.broken = None;
            // One published anew has no picture of its new engine to wait for.
            if run.stage == Stage::Starting {
                run.stage = Stage::Live;
            }
        } else if run.device.is_none() {
            let wants = run.wants.clone();
            match self.open(wants, cx) {
                Ok(device) => {
                    if let Some(run) = &mut self.run {
                        run.device = Some(device);
                    }
                }
                Err(reason) => self.end(Some(reason), cx),
            }
        }
    }

    /// Puts the other device in the running one's place once it gives pictures. Only then the old
    /// one closes.
    fn settle_next(&mut self, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let Some(next) = run.next.take_if(|next| next.size.is_some()) else {
            return;
        };
        info!("the camera goes on with the other device");
        let old = run.device.replace(next);
        run.broken = None;
        self.settle_source(cx);
        if let Some(old) = old {
            cx.media.close_camera(old.id);
        }
    }

    /// Goes from the transport to its connecting as far as it can.
    fn advance(&mut self, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if !cx.attached() {
            return;
        }
        match run.stage {
            Stage::Creating(None)
                if cx.budget.state(TransportSlot::Camera) == SlotState::Empty
                    && self.key.is_some()
                    && self.media_ready =>
            {
                let create = Create::Transport {
                    direction: Direction::Send,
                };
                match cx.matcher.create(create) {
                    Ok((ticket, _)) => {
                        if let Err(error) = cx.budget.begin_create(TransportSlot::Camera, ticket) {
                            warn!("the camera's transport: {error}");
                        }
                        run.stage = Stage::Creating(Some(ticket));
                    }
                    Err(error) => debug!("CreateTransport not sent: {error}"),
                }
            }
            Stage::Connecting(None) if self.key.is_some() => self.open_engine(cx),
            _ => {}
        }
    }

    /// Opens the engine on the transport the node made, under a key id of its own, and connects
    /// the transport.
    fn open_engine(&mut self, cx: &mut Cx<'_>) {
        let id = SenderId(self.number());
        let Some(run) = &mut self.run else {
            return;
        };
        let (Some((transport, parameters)), Some(capabilities)) =
            (&run.transport, &self.router_capabilities)
        else {
            return;
        };
        let transport = *transport;
        let registered = match cx.keys.register() {
            Ok(registered) => registered,
            Err(EngineKeyError::NotSending) => return,
            Err(error @ EngineKeyError::NoKid) => {
                self.end(Some(format!("no key for the camera: {error}")), cx);
                return;
            }
        };
        let params = OpenParams {
            router_rtp_capabilities: capabilities.clone(),
            transport: parameters.clone(),
            e2ee: Some(E2eeParams {
                format: registered.key.format,
                epoch: registered.key.epoch,
                key: registered.key.key,
                kid: registered.kid,
                counter: registered.counter,
                source: SourceBinding {
                    tag: WEBCAM_TAG,
                    stream_key: None,
                },
            }),
            video: VideoParams {
                start_bitrate: START_BPS,
                max_bitrate: START_BPS,
                codec: VideoCodec::H264,
            },
            audio: None,
        };
        let opened = match cx.media.open_engine(id, params) {
            Ok(opened) => opened,
            Err(error) => {
                cx.keys.release(registered.engine);
                self.end(
                    Some(format!("the camera's engine did not open: {error}")),
                    cx,
                );
                return;
            }
        };
        info!(%transport, kid = registered.kid, "the camera's engine is open");
        run.sender = Some(Sender {
            id,
            kid: registered.engine,
            rtp_parameters: opened.rtp_parameters,
            one_layer: false,
            started: false,
            paused: false,
            stats_due: None,
            error: None,
        });
        run.path = PathWatch::default();
        run.path.connecting(cx.now);
        let connect = Request::ConnectTransport {
            transport,
            transport_parameters: RemoteTransportParameters {
                dtls_parameters: opened.dtls_parameters,
            },
        };
        match cx.matcher.request(connect) {
            Ok(ticket) => run.stage = Stage::Connecting(Some(ticket)),
            Err(error) => {
                self.end(Some(format!("the camera's transport: {error}")), cx);
                return;
            }
        }
        // Before its source can start: nothing is sealed that is not to be.
        self.settle_engine_pause(cx);
    }

    /// Whether the camera's pictures are too small for two layers.
    fn is_small(&self) -> bool {
        let device = self.run.as_ref().and_then(|run| run.device.as_ref());
        device
            .and_then(|device| device.size)
            .is_some_and(|(width, height)| width < TWO_LAYERS_FROM.0 || height < TWO_LAYERS_FROM.1)
    }

    /// Has the node take the picture.
    fn settle_node(&mut self, cx: &mut Cx<'_>) {
        let asks = self
            .run
            .as_ref()
            .is_some_and(|run| run.stage == Stage::Publishing && run.node == Node::None);
        if !asks || !cx.attached() {
            return;
        }
        if let Err(reason) = self.check_codec() {
            self.end(Some(reason), cx);
            return;
        }
        if self.is_small()
            && let Err(error) = self.one_layer_from_now(cx)
        {
            self.end(Some(format!("the camera's engine: {error}")), cx);
            return;
        }
        let Some(run) = &mut self.run else {
            return;
        };
        let (Some(sender), Some((transport, _))) = (&run.sender, &run.transport) else {
            return;
        };
        let create = Create::Source {
            transport: *transport,
            kind: SourceType::Webcam,
            rtp_parameters: sender.rtp_parameters.clone(),
            replaces: None,
            stream_key: None,
        };
        match cx.matcher.create(create) {
            Ok((ticket, _)) => run.node = Node::Asked(ticket),
            Err(error) => debug!("CreateSource not sent: {error}"),
        }
    }

    /// Gives the engine a source over the open camera, unless it has that one.
    fn settle_source(&mut self, cx: &mut Cx<'_>) {
        let small = self.is_small();
        let Some(run) = &mut self.run else {
            return;
        };
        let ready = run.device.as_ref().filter(|device| device.size.is_some());
        let (Some(id), None, Node::Live { .. }) =
            (ready.map(|device| device.id), &run.broken, run.node)
        else {
            return;
        };
        let has_it = run.given == Some(id) && !run.dead;
        let Some(sender) = run.sender.as_mut().filter(|_| !has_it) else {
            return;
        };
        if sender.started {
            told("its source", cx.media.replace_source(sender.id, id));
            run.in_doubt = if run.dead { 0 } else { IN_DOUBT };
        } else {
            told("its source", cx.media.start(sender.id, id));
            sender.started = true;
        }
        run.given = Some(id);
        run.dead = false;
        // One that took a larger one's place: the node just hears no more of the small layer.
        if small && let Err(error) = self.one_layer_from_now(cx) {
            debug!("the camera's engine keeps two layers: {error}");
        }
    }

    /// Tells the interface the camera's state when it changed. `Off` only once its engine is gone.
    fn say(&mut self) {
        let state = match &self.run {
            None if self.closing.is_empty() => ShareState::Off,
            None => return,
            Some(run) => match (&run.picture, run.stage) {
                (Some(picture), Stage::Live) => ShareState::Live {
                    paused: run.paused,
                    options: None,
                    preview: self.preview,
                    codec: picture.codec.to_owned(),
                    hardware: picture.hardware,
                    width: picture.width,
                    height: picture.height,
                },
                _ => ShareState::Starting,
            },
        };
        if state != self.shown {
            self.shown = state.clone();
            self.out.push(CameraEvent::State(state));
        }
    }

    // ─── Ending and publishing anew ──────────────────────────────

    /// Ends the camera, saying why if it was not the person's doing.
    fn end(&mut self, reason: Option<String>, cx: &mut Cx<'_>) {
        let Some(run) = self.run.take() else {
            return;
        };
        info!(?reason, "the camera ends");
        self.unpublish(run, OnNode::All, true, cx);
        if let Some(reason) = reason {
            self.out.push(CameraEvent::Notice(camera_ended(reason)));
        }
        self.turn_again = true;
    }

    /// The transport cannot go on: the same camera on another one, unless that has happened too
    /// often lately.
    fn publish_anew(&mut self, reason: &str, cx: &mut Cx<'_>) {
        let Some(mut run) = self.run.take() else {
            return;
        };
        run.anew.retain(|at| *at + ANEW_WITHIN > cx.now);
        if run.anew.len() >= ANEW_MOST {
            self.run = Some(run);
            self.end(Some(reason.to_owned()), cx);
            return;
        }
        warn!(reason, "publishing the camera anew");
        run.anew.push(cx.now);
        self.run = Some(self.republish(run, OnNode::All, cx));
        self.turn_again = true;
    }

    /// `run` as it is before its transport. One whose device never gave a picture has none.
    fn republish(&mut self, run: Run, on_node: OnNode, cx: &mut Cx<'_>) -> Run {
        let mut run = self.unpublish(run, on_node, false, cx);
        if run.stage != Stage::Opening {
            run.stage = Stage::Creating(None);
        }
        run
    }

    /// Takes the camera off the node and away from its engine, and with `devices` closes what is
    /// open. In this order: the engine sends nothing more, the camera's light goes out, the node
    /// closes what it has, the engine closes.
    fn unpublish(&mut self, mut run: Run, on_node: OnNode, devices: bool, cx: &mut Cx<'_>) -> Run {
        if let Some(sender) = &run.sender
            && !sender.paused
        {
            told("its pause", cx.media.set_paused(sender.id, true));
        }
        if devices {
            for device in [run.device.take(), run.next.take()].into_iter().flatten() {
                cx.media.close_camera(device.id);
            }
        }
        if on_node != OnNode::Nothing {
            match run.stage {
                Stage::Creating(Some(ticket)) => self.orphan = Some(ticket),
                Stage::Connecting(Some(ticket)) => {
                    self.spent.insert(ticket);
                }
                _ => {}
            }
            match run.node {
                // It closes with the transport.
                Node::Asked(ticket) => {
                    self.spent.insert(ticket);
                }
                Node::Live { node, .. } if on_node == OnNode::All => {
                    self.owed.push(Owed::Close(node));
                }
                Node::Live { .. } | Node::None => {}
            }
            if let Some((transport, _)) = &run.transport {
                self.close_transport(*transport, cx);
            }
            self.pay(cx);
        }
        if let Some(sender) = run.sender.take() {
            cx.media.close_engine(sender.id);
            self.closing.push(Closing {
                sender: sender.id,
                kid: sender.kid,
                until: cx.now + CLOSE_LIMIT,
            });
        }
        run.transport = None;
        run.path = PathWatch::default();
        run.node = Node::None;
        run.given = None;
        run.dead = false;
        run.in_doubt = 0;
        run.stats = None;
        run
    }

    /// The key ids of the engines that are closed go back.
    fn release(&mut self, closed: impl Fn(&Closing) -> bool, cx: &mut Cx<'_>) {
        self.closing.retain(|closing| {
            let done = closed(closing);
            if done {
                cx.keys.release(closing.kid);
            }
            !done
        });
    }

    // ─── Leaving ─────────────────────────────────────────────────

    /// The leave begins: nothing more is sent, and the camera's light goes out. No camera starts
    /// from here on.
    pub fn silence(&mut self, cx: &mut Cx<'_>) {
        if self.leaving {
            return;
        }
        self.leaving = true;
        self.settle_engine_pause(cx);
        if let Some(run) = &mut self.run {
            for device in [run.device.take(), run.next.take()].into_iter().flatten() {
                cx.media.close_camera(device.id);
            }
            run.given = None;
        }
    }

    /// Takes the camera off the node, after `silence`. Returns the CloseTransport's ticket, to
    /// wait for.
    pub fn shutdown(&mut self, cx: &mut Cx<'_>) -> Option<Ticket> {
        self.silence(cx);
        self.stop(cx);
        self.transport_close
    }

    /// Whether an engine is still closing.
    pub fn is_closing(&self) -> bool {
        !self.closing.is_empty()
    }

    // ─── Time and what comes out ─────────────────────────────────

    /// When `tick` is next to be called.
    pub fn deadline(&self) -> Option<Instant> {
        let run = self.run.as_ref();
        [
            self.held.as_ref().map(|(at, _)| *at),
            run.and_then(|run| run.device.as_ref()?.until),
            run.and_then(|run| run.next.as_ref()?.until),
            run.and_then(|run| run.path.deadline()),
            run.and_then(|run| run.sender.as_ref()?.stats_due),
            self.closing.iter().map(|closing| closing.until).min(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Acts on what is due. Also to be called when the voice session is ready or resumed: what
    /// waited for a socket goes out.
    pub fn tick(&mut self, cx: &mut Cx<'_>) {
        let now = cx.now;
        let due = |at: Option<Instant>| at.is_some_and(|at| now >= at);
        if let Some((_, notice)) = self.held.take_if(|(at, _)| now >= *at) {
            self.out.push(CameraEvent::Notice(notice));
        }
        if let Some(run) = &self.run {
            const SILENT: &str = "the camera gives no picture";
            if due(run.next.as_ref().and_then(|next| next.until)) {
                self.give_up_next(SILENT, cx);
            } else if due(run.device.as_ref().and_then(|device| device.until)) {
                self.broke(SILENT.into(), cx);
            }
        }
        let stalled = self
            .run
            .as_ref()
            .and_then(|run| run.sender.as_ref())
            .is_some_and(|sender| due(sender.stats_due));
        if stalled {
            self.publish_anew("the camera's engine stopped answering", cx);
        }
        if self.closing.iter().any(|closing| now >= closing.until) {
            warn!("the camera's engine did not close in time: it is left behind");
            self.release(|closing| now >= closing.until, cx);
        }
        self.drive(cx);
    }

    pub fn take_events(&mut self) -> Vec<CameraEvent> {
        std::mem::take(&mut self.out)
    }

    /// The engine sending now: another one after the camera was published anew.
    pub fn sender(&self) -> Option<SenderId> {
        self.run.as_ref()?.sender.as_ref().map(|sender| sender.id)
    }

    /// Whether the engine takes part of the uplink: its transport connected, and it is not paused,
    /// by the person or for want of a key.
    pub fn sends(&self) -> bool {
        self.run.as_ref().is_some_and(|run| {
            let running = run.sender.as_ref().is_some_and(|sender| !sender.paused);
            running && run.path.flow() != Flow::Waiting
        })
    }

    /// Whether the engine sends the large layer alone.
    pub fn one_layer(&self) -> bool {
        let sender = self.run.as_ref().and_then(|run| run.sender.as_ref());
        sender.is_some_and(|sender| sender.one_layer)
    }

    /// The engine's last statistics.
    pub fn stats(&self) -> Option<&Stats> {
        self.run.as_ref()?.stats.as_ref()
    }

    /// How the camera's media stands, for whether an outage is over. One that is not up to its
    /// transport yet holds nothing up.
    pub fn flow(&self) -> Flow {
        match &self.run {
            Some(run) if run.sender.is_some() => run.path.flow(),
            _ => Flow::Flowing,
        }
    }

    fn number(&mut self) -> u64 {
        self.numbers += 1;
        self.numbers
    }
}
