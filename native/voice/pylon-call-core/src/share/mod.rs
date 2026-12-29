// Our screen share in the call: its state, its lease with the backend and its transport.
//
// From asked for to live, one after the other: the capture opens (a person may be choosing, so
// nothing is asked of a server before), the backend leases a stream (op 8) while the source is
// built beside it, the node makes a send transport, an engine opens on it and connects, the node
// takes the picture's source and then the sound's, the engine starts, and with the first encoded
// picture the share is live.
//
// The capture, the source, the engine and the stream each live on their own. An encoder that
// fails, another window and other options are another source on the same engine; another codec is
// another stream of the same engine, whose source takes the old one's place on the node. The
// stream key and with it the viewers stay through all of these. A new voice session, or a path
// lost for good, is another engine under another key on the same capture.
//
// No I/O, no clock and no wait: callers hand in the time, the voice socket's matcher and what
// happened; what to do comes out through `ShareMedia`, the matcher and `take_requests`. Every
// entry ends in `drive`, which does whatever can be done now. What cannot go out while no voice
// socket carries the session waits for one, the closes too, so that a share stopped then still
// leaves nothing behind on the node.

pub mod lease;
pub mod live;
pub mod plan;
pub mod source;
#[cfg(test)]
pub(crate) mod tests;

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use pylon_call_api::{
    Notice, PreferredCodec, ShareOptions, ShareRequest, ShareState, ShareTarget, SinkId,
    VideoSource,
};
use pylon_media::{
    AudioParams, CallNews, E2eeParams, Event, OpenParams, SourceBinding, Stats, VideoCodec,
    VideoParams, video::EncoderChoice,
};
use pylon_voice_e2ee::{EngineId, EngineKeyError, SendingKey};
use pylon_voice_signal::{
    ChannelCodecs, Create, Direction, ErrorCode, LocalId, Outcome, RemoteTransportParameters,
    Request, RequestMatcher, ServerMessage, Settled, Snowflake, SourceType, Ticket,
    events::EventFrame,
};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use self::{
    lease::{Answer, Lease, StreamRequest},
    plan::{CaptureTarget, Platform, SoundMode},
    source::{
        CaptureId, CaptureNews, CaptureSpec, SenderId, ShareInput, ShareKeys, ShareMedia, SourceId,
        SourcePlan,
    },
};
use crate::{
    CallEvent, emit,
    media::path_line,
    path::{Flow, PathWatch, restart_settled},
    transports::{SlotState, TransportBudget, TransportSlot},
};

/// The picture's binding in the frame AAD. The engine binds the sound itself.
const STREAM_TAG: u8 = 3;

/// How long the capture of something named may take to run. A dialog has no limit.
const CAPTURE_LIMIT: Duration = Duration::from_secs(10);
/// How long a source may be built before it counts as failed: a driver that hangs while its encoder
/// opens says nothing.
const BUILD_LIMIT: Duration = Duration::from_secs(10);
/// A connected engine reports every second. None for this long is an engine that hangs.
const STATS_LIMIT: Duration = Duration::from_secs(5);
/// How often a share is published anew on its own within `ANEW_WITHIN` before it ends.
const ANEW_MOST: usize = 2;
const ANEW_WITHIN: Duration = Duration::from_secs(60);
/// How long an engine's close is waited for before it is left behind.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
/// How long a closed shared window is waited for to be replaced: the 2 s between two looks at the
/// windows, and the 5 s one look may take.
const FOLLOW_LIMIT: Duration = Duration::from_secs(7);
/// The node closes a share's sources just before it says that we are in another channel, so why
/// they closed is told only when no such news came for this long.
const MOVE_NEWS_WITHIN: Duration = Duration::from_secs(1);
/// The rate every capture is opened for, the highest the options offer: a running share may be
/// asked for more frames than it began with, and its capture cannot.
const CAPTURE_FPS: u32 = 60;
/// Statistics after a source was replaced during which a failure may still be the old one's: the
/// news does not say whose it is, and can be on its way while the new one is put in.
const IN_DOUBT: u8 = 2;

const WENT_AWAY: &str = "what was shared went away";
const NO_CODEC: &str = "this channel takes no video that can be sent from here";
const NOT_BUILT: &str = "the encoder did not open in time";

/// What the share works with at each entry.
pub struct Cx<'a> {
    pub now: Instant,
    pub matcher: &'a mut RequestMatcher,
    pub budget: &'a mut TransportBudget,
    pub keys: &'a mut dyn ShareKeys,
    pub media: &'a mut dyn ShareMedia,
}

impl Cx<'_> {
    /// Whether a socket carries the ready session: requests go out.
    fn attached(&self) -> bool {
        self.matcher.is_ready() && !self.matcher.is_detached()
    }
}

/// What the interface is told.
#[derive(Debug, Clone, PartialEq)]
pub enum ShareEvent {
    State(ShareState),
    Notice(Notice),
}

impl From<ShareEvent> for CallEvent {
    fn from(event: ShareEvent) -> Self {
        match event {
            ShareEvent::State(state) => CallEvent::Share(state),
            ShareEvent::Notice(notice) => CallEvent::Notice(notice),
        }
    }
}

/// What holds for every share of the stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareSetup {
    /// `VideoSettings::share_max_bitrate_kbps`.
    pub limit_kbps: u32,
    /// `VideoSettings::software_only`: the next share is encoded on the CPU.
    pub software_only: bool,
    /// Whether test targets are taken.
    pub test_sources: bool,
    pub platform: Platform,
    /// This process.
    pub pid: u32,
}

impl ShareSetup {
    pub fn new(limit_kbps: u32, software_only: bool, test_sources: bool) -> Self {
        Self {
            limit_kbps,
            software_only,
            test_sources,
            platform: Platform::HERE,
            pid: std::process::id(),
        }
    }
}

/// How far the share is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The capture opens.
    Choosing,
    /// The lease: to ask for, asked for.
    Leasing,
    /// The transport: to ask for once its slot is free, asked for.
    Creating(Option<Ticket>),
    /// The engine: to open once there is a key, opened and its transport connecting.
    Connecting(Option<Ticket>),
    /// The node is asked for the picture's source.
    Publishing,
    /// The node has it; no picture is encoded yet.
    Opening,
    Live,
}

/// A capture.
#[derive(Debug)]
struct Capture {
    id: CaptureId,
    target: CaptureTarget,
    /// When it is given up unless it runs by then.
    until: Option<Instant>,
    /// Its size, once it runs.
    size: Option<(u32, u32)>,
    /// It ended by itself.
    ended: Option<Instant>,
}

/// A source no engine was given yet.
#[derive(Debug)]
struct Built {
    id: SourceId,
    plan: SourcePlan,
    ready: bool,
    /// When it counts as failed unless it is ready by then.
    until: Instant,
}

impl Built {
    /// When it is given up, while it is not ready.
    fn late_at(&self) -> Option<Instant> {
        (!self.ready).then_some(self.until)
    }
}

/// What takes the running share's place once it is ready.
#[derive(Debug)]
struct Next {
    capture: Capture,
    options: ShareOptions,
    choice: EncoderChoice,
    source: Option<Built>,
    /// The person chose it: they are told if it does not come. Nobody waits for a window that is
    /// followed.
    asked: bool,
}

/// One of our sources on the node, with the pause the node has for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Node {
    #[default]
    None,
    /// CreateSource sent. One that replaces another takes over its pause.
    Asked {
        ticket: Ticket,
        replaces: Option<LocalId>,
        paused: bool,
    },
    Live {
        node: LocalId,
        paused: bool,
    },
}

impl Node {
    fn is_asked(self, ticket: Ticket) -> bool {
        matches!(self, Node::Asked { ticket: asked, .. } if asked == ticket)
    }

    /// The source a new one is to replace, and its pause.
    fn live(self) -> (Option<LocalId>, bool) {
        match self {
            Node::Live { node, paused } => (Some(node), paused),
            Node::None | Node::Asked { .. } => (None, false),
        }
    }
}

/// The share's sound.
#[derive(Debug, Default)]
struct Sound {
    /// What the engine has audio declared for, with its RTP parameters.
    declared: Option<(SoundMode, Value)>,
    node: Node,
    /// It could not be had or ended: not tried again until something else is asked for.
    lost: bool,
}

/// The engine on the transport.
#[derive(Debug)]
struct Sender {
    id: SenderId,
    kid: EngineId,
    codec: VideoCodec,
    /// The RTP parameters of its stream, which the node has unless `unpublished`.
    rtp_parameters: Value,
    unpublished: bool,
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

/// The share there is.
#[derive(Debug)]
struct Run {
    options: ShareOptions,
    capture: Capture,
    next: Option<Next>,
    stage: Stage,
    choice: EncoderChoice,
    /// The hardware encoder failed: every later source of this share is software.
    software: bool,
    /// The fall to software is not proven by a picture yet.
    fell: bool,
    /// The codecs whose encoder did not open.
    failed: Vec<VideoCodec>,
    /// The codec wanted; the engine's follows.
    codec: VideoCodec,
    source: Option<Built>,
    /// What the engine's source was built with.
    given: Option<SourcePlan>,
    /// The engine's source failed.
    dead: bool,
    in_doubt: u8,
    transport: Option<(LocalId, Value)>,
    path: PathWatch,
    sender: Option<Sender>,
    picture_node: Node,
    sound: Sound,
    paused: bool,
    picture: Option<Picture>,
    stats: Option<Stats>,
    /// A stream of this share was given back before.
    again: bool,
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

/// What of a share's on the node is closed with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnNode {
    All,
    /// The node closed the sources itself.
    Transport,
    /// The session is gone and everything with it.
    Nothing,
}

/// Our screen share, for the whole stay in the call.
#[derive(Debug)]
pub struct Share {
    setup: ShareSetup,
    channel: Option<Snowflake>,
    router_capabilities: Option<Value>,
    codecs: Option<ChannelCodecs>,
    key: Option<SendingKey>,
    media_ready: bool,
    leaving: bool,
    restore_token: Option<String>,
    preview: Option<SinkId>,
    /// The last number given to a capture, a source or an engine.
    numbers: u64,
    run: Option<Run>,
    lease: Lease,
    closing: Vec<Closing>,
    owed: Vec<Owed>,
    /// The CreateTransport of a share that ended before its answer: what it makes is closed.
    orphan: Option<Ticket>,
    /// The CloseTransport under way.
    transport_close: Option<Ticket>,
    /// Requests of ours whose answer changes nothing any more.
    spent: HashSet<Ticket>,
    shown: ShareState,
    /// Why the share ended, told at this time unless we turn out to have moved.
    held: Option<(Instant, Notice)>,
    out: Vec<ShareEvent>,
    /// Something changed that an earlier step of `drive` acts on.
    turn_again: bool,
}

fn share_ended(reason: impl Into<String>) -> Notice {
    Notice::ShareEnded {
        source: VideoSource::Screen,
        reason: Some(reason.into()),
    }
}

fn share_unchanged(reason: impl Into<String>) -> Notice {
    Notice::ShareUnchanged {
        source: VideoSource::Screen,
        reason: reason.into(),
    }
}

/// An order to an engine that only a stopped one refuses, which its own events tell.
fn told(what: &str, result: Result<(), String>) {
    if let Err(error) = result {
        debug!("the share's engine did not take {what}: {error}");
    }
}

impl Share {
    pub fn new(setup: ShareSetup, restore_token: Option<String>) -> Self {
        Self {
            setup,
            channel: None,
            router_capabilities: None,
            codecs: None,
            key: None,
            media_ready: false,
            leaving: false,
            restore_token,
            preview: None,
            numbers: 0,
            run: None,
            lease: Lease::default(),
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

    /// Shares `request`. While a share runs this opens a second capture, which takes the first
    /// one's place once it is ready; until then, and if it never is, nothing changes.
    pub fn start(&mut self, request: ShareRequest, cx: &mut Cx<'_>) {
        if self.leaving {
            return;
        }
        let ShareRequest { target, options } = request;
        let change = self
            .run
            .as_ref()
            .is_some_and(|run| run.stage != Stage::Choosing);
        if change {
            self.start_next(&target, options, true, cx);
        } else {
            self.drop_next(cx);
            if let Some(run) = self.run.take() {
                cx.media.drop_capture(run.capture.id);
            }
            if let Err(reason) = self.start_first(&target, options, cx) {
                warn!(reason, "the share does not start");
                self.out.push(ShareEvent::Notice(share_ended(reason)));
            }
        }
        self.drive(cx);
    }

    fn start_first(
        &mut self,
        target: &ShareTarget,
        options: ShareOptions,
        cx: &mut Cx<'_>,
    ) -> Result<(), String> {
        let target = self.target(target)?;
        if self.channel.is_none() || !cx.matcher.is_ready() {
            return Err("not connected to the call".into());
        }
        if !self.media_ready || self.key.is_none() {
            return Err("the call's encryption is not ready yet".into());
        }
        let (choice, codec) = self.choose(options.codec, &[], false, cx).ok_or(NO_CODEC)?;
        let token = self.restore_token.clone();
        let capture = self.open_capture(target, choice, token, cx)?;
        self.held = None;
        self.run = Some(Run {
            options,
            capture,
            next: None,
            stage: Stage::Choosing,
            choice,
            software: false,
            fell: false,
            failed: Vec::new(),
            codec,
            source: None,
            given: None,
            dead: false,
            in_doubt: 0,
            transport: None,
            path: PathWatch::default(),
            sender: None,
            picture_node: Node::None,
            sound: Sound::default(),
            paused: false,
            picture: None,
            stats: None,
            again: false,
            anew: Vec::new(),
        });
        Ok(())
    }

    /// Without the token of the capture before: the person wants to choose something else.
    fn start_next(
        &mut self,
        target: &ShareTarget,
        options: ShareOptions,
        asked: bool,
        cx: &mut Cx<'_>,
    ) {
        self.drop_next(cx);
        let choice = self
            .run
            .as_ref()
            .map_or(EncoderChoice::Hardware, |run| run.choice);
        let opened = self
            .target(target)
            .and_then(|target| self.open_capture(target, choice, None, cx));
        match (opened, &mut self.run) {
            (Ok(capture), Some(run)) => {
                // It has a limit of its own now.
                run.capture.until = None;
                run.next = Some(Next {
                    capture,
                    options,
                    choice: run.choice,
                    source: None,
                    asked,
                });
            }
            (Err(reason), _) => self.stays(asked.then_some(reason), cx),
            (Ok(_), None) => {}
        }
    }

    fn target(&self, target: &ShareTarget) -> Result<CaptureTarget, String> {
        plan::capture_target(target, self.setup.platform, self.setup.test_sources)
    }

    fn open_capture(
        &mut self,
        target: CaptureTarget,
        choice: EncoderChoice,
        restore_token: Option<String>,
        cx: &mut Cx<'_>,
    ) -> Result<Capture, String> {
        let id = CaptureId(self.number());
        let asks = target == CaptureTarget::Desktop;
        let spec = CaptureSpec {
            target,
            choice,
            max_fps: CAPTURE_FPS,
            restore_token: restore_token.filter(|_| asks),
        };
        cx.media.open_capture(id, &spec)?;
        Ok(Capture {
            id,
            target: spec.target,
            until: (!asks).then(|| cx.now + CAPTURE_LIMIT),
            size: None,
            ended: None,
        })
    }

    /// Other options for the running share. The stream and its viewers stay.
    pub fn retune(&mut self, options: ShareOptions, cx: &mut Cx<'_>) {
        if let Some(next) = self.run.as_mut().and_then(|run| run.next.as_mut()) {
            next.options = options.clone();
        }
        self.apply_options(options, cx);
        self.drive(cx);
    }

    fn apply_options(&mut self, options: ShareOptions, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let codec_asked = run.options.codec != options.codec;
        if run.options.sound != options.sound {
            run.sound.lost = false;
        }
        run.options = options;
        // Only asked for anew: a codec that is allowed again moves nothing by itself.
        if codec_asked {
            self.choose_again(cx);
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

    /// The settings a share follows. The limit holds from now on (`limit_bps`), the encoder from
    /// the next share on.
    pub fn set_limits(&mut self, limit_kbps: u32, software_only: bool) {
        self.setup.limit_kbps = limit_kbps;
        self.setup.software_only = software_only;
    }

    /// The most the share may send, whatever the link has room for: what its size, rate and codec
    /// are worth, and the person's limit. `None` without a share.
    pub fn limit_bps(&self) -> Option<u64> {
        let run = self.run.as_ref()?;
        let size = run.capture.size?;
        Some(self.bitrates(run, size).max)
    }

    /// The share's part of the uplink, and whether no camera has another.
    pub fn set_cap(&mut self, bps: u64, alone: bool, cx: &mut Cx<'_>) {
        if let (Some(sender), Some(limit)) = (self.sender(), self.limit_bps()) {
            told("its cap", cx.media.set_cap(sender, bps, limit, alone));
        }
    }

    /// The sink our own preview is shown as, or no longer: said with the share's state.
    pub fn set_preview(&mut self, preview: Option<SinkId>) {
        self.preview = preview;
        self.say();
    }

    // ─── What it is told ─────────────────────────────────────────

    pub fn set_router_capabilities(&mut self, capabilities: Value, cx: &mut Cx<'_>) {
        self.router_capabilities = Some(capabilities);
        self.drive(cx);
    }

    /// The channel we are in, as confirmed: another one than before ends the share. The backend
    /// has taken its stream away by then, and the node has closed its sources, not its transport.
    pub fn set_channel(&mut self, channel: &Snowflake, cx: &mut Cx<'_>) {
        if self.channel.as_ref() == Some(channel) {
            return;
        }
        let moved = self.channel.replace(channel.clone()).is_some();
        if moved {
            self.codecs = None;
            self.held = None;
            self.lease.forget();
            if let Some(run) = self.run.take() {
                info!("we moved: the share ends");
                self.unpublish(run, OnNode::Transport, true, cx);
            }
        }
        self.drive(cx);
    }

    /// The channel's codecs, from a snapshot or `Codecs`. A codec in use that left them gives way
    /// to the first a share would start with now; with none left the share goes on, and whoever
    /// cannot decode it cannot watch it.
    pub fn set_codecs(&mut self, codecs: Option<&ChannelCodecs>, cx: &mut Cx<'_>) {
        self.codecs = codecs.cloned();
        let gone = self
            .run
            .as_ref()
            .is_some_and(|run| !plan::allowed(self.codecs.as_ref(), run.codec));
        if gone {
            self.choose_again(cx);
        }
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

    /// The voice session is over and its matcher closed: the engine goes, the capture stays, and
    /// the share is published anew in the next session.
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

    /// A frame of the event socket: false when it is not about our own stream.
    pub fn event_answer(&mut self, frame: &EventFrame, cx: &mut Cx<'_>) -> bool {
        let Some(answer) = self.lease.answer(frame, cx.now) else {
            return false;
        };
        self.lease_answered(answer, cx);
        self.drive(cx);
        true
    }

    fn lease_answered(&mut self, answer: Option<Answer>, cx: &mut Cx<'_>) {
        if let Some(Answer::Refused(reason)) = answer {
            self.end(Some(reason), cx);
        }
    }

    /// `Closed`: our nodes the node closed.
    pub fn closed(&mut self, nodes: &[LocalId], cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let gone = |node: &Node| matches!(node, Node::Live { node, .. } if nodes.contains(node));
        let sound = gone(&run.sound.node);
        if sound {
            run.sound.node = Node::None;
        }
        // One being replaced closes as its successor comes: it is not `Live` here any more.
        if gone(&run.picture_node) {
            run.picture_node = Node::None;
            self.end(None, cx);
            let notice = share_ended("the server ended the share");
            self.held = Some((cx.now + MOVE_NEWS_WITHIN, notice));
        } else if sound {
            if let Some(sender) = &run.sender {
                told("the end of its sound", cx.media.end_audio(sender.id));
            }
            self.lose_sound("the server ended the share's sound");
        }
        self.drive(cx);
    }

    /// What a look at the windows found that began at `since`, for the window of
    /// `followed_window`: the window that took its place, or `None`.
    pub fn followed(&mut self, since: Instant, found: Option<String>, cx: &mut Cx<'_>) {
        let Some(run) = &self.run else {
            return;
        };
        let waits = run.capture.ended.is_some_and(|ended| since >= ended);
        match found {
            _ if run.next.is_some() => {}
            Some(id) => {
                let options = run.options.clone();
                self.start_next(&ShareTarget::Source(id), options, false, cx);
            }
            None if waits => self.end(Some(WENT_AWAY.into()), cx),
            None => {}
        }
        self.drive(cx);
    }

    /// The window shared, whose place another of its program may take.
    pub fn followed_window(&self) -> Option<&str> {
        match &self.run.as_ref()?.capture.target {
            CaptureTarget::Window { id, .. } => Some(id),
            _ => None,
        }
    }

    /// News of a capture, a source or an engine. Once we leave the captures are gone, and what ends
    /// for that is no failure: only the engines' closes are waited for.
    pub fn input(&mut self, input: ShareInput, cx: &mut Cx<'_>) {
        match input {
            ShareInput::EngineClosed(id) => {
                self.release(|closing| closing.sender == id, cx);
            }
            _ if self.leaving => return,
            ShareInput::Capture(id, news) => self.capture_news(id, news, cx),
            ShareInput::Source(id, built) => self.source_built(id, built, cx),
            ShareInput::Engine(id, event) if self.sender() == Some(id) => {
                self.engine_event(*event, cx);
            }
            ShareInput::EngineLost(id) if self.sender() == Some(id) => self.engine_gone(cx),
            // Of an engine being closed.
            ShareInput::Engine(..) | ShareInput::EngineLost(_) => {}
        }
        self.drive(cx);
    }

    fn capture_news(&mut self, id: CaptureId, news: CaptureNews, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let current = run.capture.id == id;
        let capture = match &mut run.next {
            _ if current => &mut run.capture,
            Some(next) if next.capture.id == id => &mut next.capture,
            _ => return,
        };
        match news {
            CaptureNews::Ready {
                width,
                height,
                restore_token,
            } => {
                info!(width, height, "the share's capture runs");
                capture.size = Some((width, height));
                capture.until = None;
                if restore_token.is_some() {
                    self.restore_token = restore_token;
                }
                if run.stage == Stage::Choosing {
                    run.stage = Stage::Leasing;
                }
            }
            CaptureNews::Changed { width, height } => capture.size = Some((width, height)),
            CaptureNews::Cancelled if current => self.end(None, cx),
            CaptureNews::Failed(reason) if current && capture.size.is_none() => {
                self.end(Some(reason), cx);
            }
            CaptureNews::Failed(reason) if current => {
                warn!(reason, "the share's capture broke");
                self.capture_ended(cx);
            }
            CaptureNews::Ended if current => self.capture_ended(cx),
            CaptureNews::Cancelled => self.give_up_next(None, cx),
            CaptureNews::Failed(reason) => self.give_up_next(Some(reason), cx),
            CaptureNews::Ended => self.give_up_next(Some(WENT_AWAY.into()), cx),
        }
    }

    /// What is shared went away. Another capture under way may still take its place, and so may
    /// another window of the same program.
    fn capture_ended(&mut self, cx: &mut Cx<'_>) {
        let follows = self.followed_window().is_some();
        let Some(run) = &mut self.run else {
            return;
        };
        run.capture.ended = Some(cx.now);
        // Its source ended with it, which looks like a failure when it is heard of first.
        if run.fell {
            run.fell = false;
            run.software = false;
            run.choice = EncoderChoice::Hardware;
            if let Some(next) = &mut run.next {
                let built = next.source.as_ref().map(|source| source.plan.choice);
                next.choice = built.unwrap_or(EncoderChoice::Hardware);
            }
        }
        if run.next.is_some() {
            return;
        }
        if follows {
            run.capture.until = Some(cx.now + FOLLOW_LIMIT);
        } else {
            self.end(Some(WENT_AWAY.into()), cx);
        }
    }

    /// What was to take the running capture's place does not, for `reason` unless the person said
    /// no.
    fn give_up_next(&mut self, reason: Option<String>, cx: &mut Cx<'_>) {
        let next = self.run.as_ref().and_then(|run| run.next.as_ref());
        let asked = next.is_some_and(|next| next.asked);
        self.drop_next(cx);
        self.stays(reason.filter(|_| asked), cx);
    }

    /// The share goes on with what it has, said with `tell`, unless that has gone meanwhile.
    fn stays(&mut self, tell: Option<String>, cx: &mut Cx<'_>) {
        let Some(run) = &self.run else {
            return;
        };
        if run.capture.ended.is_some() {
            self.end(Some(WENT_AWAY.into()), cx);
            return;
        }
        info!(reason = tell, "the share stays as it is");
        self.out
            .extend(tell.map(|reason| ShareEvent::Notice(share_unchanged(reason))));
    }

    fn drop_next(&mut self, cx: &mut Cx<'_>) {
        if let Some(next) = self.run.as_mut().and_then(|run| run.next.take()) {
            if let Some(source) = next.source {
                cx.media.drop_source(source.id);
            }
            cx.media.drop_capture(next.capture.id);
        }
    }

    fn source_built(&mut self, id: SourceId, built: Result<(), String>, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if let Some(source) = run.source.as_mut().filter(|source| source.id == id) {
            match built {
                Ok(()) => source.ready = true,
                Err(reason) => {
                    let codec = source.plan.codec;
                    run.source = None;
                    self.encoder_failed(codec, reason, cx);
                }
            }
            return;
        }
        let Some(next) = &mut run.next else {
            return;
        };
        let Some(source) = next.source.as_mut().filter(|source| source.id == id) else {
            return;
        };
        match built {
            Ok(()) => source.ready = true,
            Err(reason) if next.choice == EncoderChoice::Hardware => {
                warn!(reason, "no hardware encoder for what is shared next");
                next.source = None;
                next.choice = EncoderChoice::Software;
            }
            Err(reason) => {
                warn!(reason, "no encoder for what is shared next");
                next.source = None;
                self.give_up_next(Some(reason), cx);
            }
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
                if let (Some(width), Some(height)) = (stats.encoded_width, stats.encoded_height) {
                    let picture = Picture {
                        codec: stats.codec,
                        hardware: stats
                            .hardware
                            .unwrap_or(run.choice == EncoderChoice::Hardware),
                        width,
                        height,
                    };
                    if !picture.hardware {
                        run.fell = false;
                    }
                    run.picture = Some(picture);
                    if run.stage == Stage::Opening {
                        info!("the share is live");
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
                info!(?outcome, "the share's ICE restart ended");
                run.path.restart_ended(&outcome, now)
            }
            Event::Call(CallNews::RouteLost(lost)) => {
                run.path.route_lost(lost.error, lost.address_gone, now)
            }
            Event::Call(CallNews::SourceFailed { message }) => {
                self.source_failed(message, cx);
                None
            }
            Event::EncoderFailed { codec, message } => {
                // One of a codec the stream has left says nothing.
                if sender.codec == codec && run.codec == codec {
                    self.encoder_failed(codec, message, cx);
                }
                None
            }
            Event::AudioFailed { message } => {
                if run.sound.declared.is_some() {
                    let node = run.sound.node;
                    if let Node::Live { node, .. } = node {
                        self.owed.push(Owed::Close(node));
                        run.sound.node = Node::None;
                    }
                    self.lose_sound(&message);
                }
                None
            }
            Event::Error { message, fatal } => {
                warn!(fatal, "the share's engine: {message}");
                if fatal {
                    sender.error = Some(message);
                }
                None
            }
            Event::Closed(reason) => {
                warn!(?reason, "the share's engine stopped");
                self.engine_gone(cx);
                None
            }
            Event::KeyFrameRequest(_) => None,
        };
        if let (Some(change), Some(run)) = (change, &self.run) {
            let transport = run.transport.as_ref().map(|(transport, _)| *transport);
            emit(path_line("Share", transport, &change));
        }
    }

    fn engine_gone(&mut self, cx: &mut Cx<'_>) {
        let error = self
            .run
            .as_mut()
            .and_then(|run| run.sender.as_mut())
            .and_then(|sender| sender.error.take());
        self.publish_anew(
            &error.unwrap_or_else(|| "the share's transport stopped".into()),
            cx,
        );
    }

    // ─── Encoders and codecs ─────────────────────────────────────

    /// The encoder and the codec a share takes now: hardware while it has a codec the channel
    /// takes and did not fail, else software.
    fn choose(
        &self,
        preferred: PreferredCodec,
        failed: &[VideoCodec],
        software: bool,
        cx: &Cx<'_>,
    ) -> Option<(EncoderChoice, VideoCodec)> {
        let first = |choice: EncoderChoice| {
            plan::codec_order(preferred, self.codecs.as_ref(), &cx.media.codecs(choice))
                .into_iter()
                .find(|codec| !failed.contains(codec))
                .map(|codec| (choice, codec))
        };
        let hardware = (!software && !self.setup.software_only)
            .then(|| first(EncoderChoice::Hardware))
            .flatten();
        hardware.or_else(|| first(EncoderChoice::Software))
    }

    /// Changes the encoder and the codec to what the share takes now, if there is anything.
    fn choose_again(&mut self, cx: &Cx<'_>) -> bool {
        let Some(run) = &self.run else {
            return false;
        };
        // A share that began on the CPU stays there, whatever the settings say by now.
        let software = run.software || run.choice == EncoderChoice::Software;
        let chosen = self.choose(run.options.codec, &run.failed, software, cx);
        match (chosen, &mut self.run) {
            (Some((choice, codec)), Some(run)) => {
                if codec != run.codec {
                    info!(
                        from = run.codec.name(),
                        to = codec.name(),
                        "the share's codec"
                    );
                }
                run.choice = choice;
                run.codec = codec;
                true
            }
            _ => false,
        }
    }

    /// The encoder did not open in `codec`. AV1 gives way to the next codec; H264 is what every
    /// encoder here makes, so without it the encoder is what gives way.
    fn encoder_failed(&mut self, codec: VideoCodec, reason: String, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if codec == VideoCodec::Av1 && run.choice == EncoderChoice::Hardware {
            warn!(reason, "the AV1 encoder did not open");
            run.failed.push(codec);
            if !self.choose_again(cx) {
                self.end(Some(reason), cx);
            }
            return;
        }
        self.fall_to_software(reason, cx);
    }

    /// The running source failed.
    fn source_failed(&mut self, reason: String, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        // A capture that ended takes its source with it.
        if run.capture.ended.is_some() {
            return;
        }
        run.dead = true;
        if run.in_doubt > 0 {
            info!(
                reason,
                "a source failed around its replacement: building it once more"
            );
            run.in_doubt = 0;
            return;
        }
        self.fall_to_software(reason, cx);
    }

    fn fall_to_software(&mut self, reason: String, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if run.choice == EncoderChoice::Software {
            self.end(Some(reason), cx);
            return;
        }
        warn!(
            reason,
            "the hardware encoder failed: the share goes on in software"
        );
        run.software = true;
        run.fell = true;
        run.dead = true;
        let (preferred, codec) = (run.options.codec, run.codec);
        let codec = self.software_codec(preferred, codec, cx);
        match (codec, &mut self.run) {
            (Some(codec), Some(run)) => {
                run.choice = EncoderChoice::Software;
                run.codec = codec;
                if let Some(next) = &mut run.next {
                    next.choice = EncoderChoice::Software;
                }
            }
            _ => self.end(Some(reason), cx),
        }
    }

    /// The codec a share in `codec` goes on with in software: the same if software makes it, so
    /// that the stream stays too.
    fn software_codec(
        &self,
        preferred: PreferredCodec,
        codec: VideoCodec,
        cx: &Cx<'_>,
    ) -> Option<VideoCodec> {
        if cx.media.codecs(EncoderChoice::Software).contains(&codec) {
            return Some(codec);
        }
        self.choose(preferred, &[], true, cx)
            .map(|(_, codec)| codec)
    }

    fn bitrates(&self, run: &Run, size: (u32, u32)) -> plan::Bitrates {
        self.bitrates_of(&run.options, run.codec, size)
    }

    fn bitrates_of(
        &self,
        options: &ShareOptions,
        codec: VideoCodec,
        size: (u32, u32),
    ) -> plan::Bitrates {
        let size = plan::fitted_size(size, plan::max_size(options.height));
        let ceiling = plan::ceiling_bps(size, options.fps, codec, options.optimize);
        plan::bitrates(ceiling, self.setup.limit_kbps)
    }

    /// What a source of `capture` is built with; `None` while it does not run.
    fn source_plan(
        &self,
        capture: &Capture,
        options: &ShareOptions,
        codec: VideoCodec,
        choice: EncoderChoice,
    ) -> Option<SourcePlan> {
        let size = capture.size.filter(|_| capture.ended.is_none())?;
        let (max_width, max_height) = plan::max_size(options.height);
        Some(SourcePlan {
            capture: capture.id,
            fps: options.fps,
            max_width,
            max_height,
            max_bitrate: self.bitrates_of(options, codec, size).max,
            codec,
            choice,
            degrade: plan::degrade(options.optimize),
        })
    }

    // ─── Requests that came back ─────────────────────────────────

    /// A settled request: false when it is not the share's. Nothing of it ends the voice session.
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
                    cx.budget.mark_created(TransportSlot::Share, *transport);
                    self.close_transport(*transport, cx);
                }
                _ => cx.budget.create_failed(TransportSlot::Share),
            }
            return true;
        }
        if self.transport_close == Some(ticket) {
            self.transport_close = None;
            let state = cx.budget.state(TransportSlot::Share);
            if matches!(state, SlotState::Closing { ticket: Some(t), .. } if t == ticket) {
                cx.budget.mark_closed(TransportSlot::Share);
            }
            return true;
        }
        let Some(run) = &mut self.run else {
            return false;
        };
        if run.path.is_restart(ticket) {
            let sender = run.sender.as_ref().map(|sender| sender.id);
            restart_settled(&mut run.path, outcome, |ice| {
                let sender = sender.ok_or("the share has no engine")?;
                cx.media.restart_ice(sender, ice)
            });
        } else if run.stage == Stage::Creating(Some(ticket)) {
            match outcome {
                Outcome::Answered(ServerMessage::Transport {
                    transport,
                    parameters,
                }) => {
                    cx.budget.mark_created(TransportSlot::Share, *transport);
                    run.transport = Some((*transport, parameters.clone()));
                    run.stage = Stage::Connecting(None);
                }
                failed => {
                    cx.budget.create_failed(TransportSlot::Share);
                    run.stage = Stage::Creating(None);
                    self.refused("the share's transport", failed, cx);
                }
            }
        } else if run.stage == Stage::Connecting(Some(ticket)) {
            match outcome {
                Outcome::Answered(ServerMessage::TransportConnected { .. }) => {
                    run.stage = Stage::Publishing;
                }
                failed => self.refused("the share's transport", failed, cx),
            }
        } else if run.picture_node.is_asked(ticket) {
            self.picture_answered(outcome, cx);
        } else if run.sound.node.is_asked(ticket) {
            self.sound_answered(outcome, cx);
        } else {
            return false;
        }
        true
    }

    /// A request the share cannot do without failed.
    fn refused(&mut self, what: &str, outcome: &Outcome, cx: &mut Cx<'_>) {
        let reason = match outcome {
            Outcome::Failed(error) => format!("{what}: {error}"),
            other => format!("{what}: {other:?}"),
        };
        self.end(Some(reason), cx);
    }

    fn picture_answered(&mut self, outcome: &Outcome, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let (
            Node::Asked {
                replaces, paused, ..
            },
            Some(sender),
        ) = (run.picture_node, &mut run.sender)
        else {
            return;
        };
        match outcome {
            Outcome::Answered(ServerMessage::Source { node, .. }) => {
                run.picture_node = Node::Live {
                    node: *node,
                    paused,
                };
                sender.unpublished = false;
                if run.stage == Stage::Publishing {
                    run.stage = Stage::Opening;
                }
                if sender.started {
                    told("its new stream", cx.media.start_stream(sender.id));
                }
                info!(source = %node, codec = sender.codec.name(), "the node has the share");
            }
            Outcome::Failed(error) if error.error.code == ErrorCode::InvalidArgument => {
                // The channel's codecs changed under the request; which ones it has now may not
                // have been heard of yet.
                warn!(%error, codec = sender.codec.name(), "the node does not take the share's codec");
                run.picture_node = replaces.map_or(Node::None, |node| Node::Live { node, paused });
                let refused = sender.codec;
                if run.codec == refused {
                    run.failed.push(refused);
                    if !self.choose_again(cx) {
                        self.refused("the share's source", outcome, cx);
                    }
                }
            }
            Outcome::Failed(error) if error.denied() && self.lease.is_stale(cx.now) => {
                run.picture_node = Node::None;
                self.publish_anew("the share's stream was no longer ours", cx);
            }
            failed => self.refused("the share's source", failed, cx),
        }
    }

    fn wants(&self, codec: VideoCodec) -> bool {
        self.run.as_ref().is_some_and(|run| run.codec == codec)
    }

    fn sound_answered(&mut self, outcome: &Outcome, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let (
            Node::Asked {
                replaces, paused, ..
            },
            Some(sender),
        ) = (run.sound.node, &run.sender)
        else {
            return;
        };
        run.sound.node = Node::None;
        match (outcome, &run.sound.declared) {
            (Outcome::Answered(ServerMessage::Source { node, .. }), Some((mode, _))) => {
                match cx.media.start_audio(sender.id, mode) {
                    Ok(()) => {
                        run.sound.node = Node::Live {
                            node: *node,
                            paused,
                        };
                    }
                    Err(error) => {
                        self.owed.push(Owed::Close(*node));
                        told("the end of its sound", cx.media.end_audio(sender.id));
                        self.lose_sound(&error);
                    }
                }
            }
            // It ended while the node made its source.
            (Outcome::Answered(ServerMessage::Source { node, .. }), None) => {
                self.owed.push(Owed::Close(*node));
            }
            (failed, declared) => {
                self.owed.extend(replaces.map(Owed::Close));
                if declared.is_some() {
                    let reason = match failed {
                        Outcome::Failed(error) => error.to_string(),
                        other => format!("{other:?}"),
                    };
                    told("the end of its sound", cx.media.end_audio(sender.id));
                    self.lose_sound(&reason);
                }
            }
        }
    }

    /// The share goes on without its sound.
    fn lose_sound(&mut self, reason: &str) {
        if let Some(run) = &mut self.run {
            run.sound.declared = None;
            run.sound.lost = true;
            warn!(reason, "the share's sound is lost");
            self.out
                .push(ShareEvent::Notice(Notice::ShareSoundLost(reason.into())));
        }
    }

    // ─── Doing what can be done now ──────────────────────────────

    fn drive(&mut self, cx: &mut Cx<'_>) {
        loop {
            self.turn_again = false;
            self.pay(cx);
            self.settle_path(cx);
            self.advance(cx);
            self.settle_codec(cx);
            self.settle_next(cx);
            self.settle_source(cx);
            self.settle_sound(cx);
            self.settle_pause(cx);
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
                            cx.budget.begin_close(TransportSlot::Share, Some(ticket));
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
        cx.budget.begin_close(TransportSlot::Share, None);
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
                    info!(%transport, "the share's path is dead: restarting ICE");
                    run.path.asked(ticket);
                }
                Err(error) => run.path.refused(format!("RestartIce not sent: {error}")),
            }
        }
        if let Some(loss) = run.path.lost(cx.now) {
            let reason = loss.as_str();
            emit(json!({
                "event": "media_path_lost",
                "direction": "Share",
                "reason": reason,
                "detail": loss.detail(),
            }));
            self.publish_anew(&format!("the share's path is lost ({reason})"), cx);
        }
    }

    /// Goes from the lease to the connecting transport as far as it can.
    fn advance(&mut self, cx: &mut Cx<'_>) {
        while let Some(run) = &mut self.run {
            match run.stage {
                Stage::Leasing if self.lease.is_idle() => {
                    let keyed = self.media_ready && self.key.is_some();
                    let (true, true, Some(channel)) = (cx.attached(), keyed, &self.channel) else {
                        return;
                    };
                    self.lease.ask(channel, run.again, cx.now);
                    return;
                }
                Stage::Leasing => {
                    if self.lease.key().is_none() {
                        return;
                    }
                    run.stage = match run.transport {
                        Some(_) => Stage::Connecting(None),
                        None => Stage::Creating(None),
                    };
                }
                Stage::Creating(None) | Stage::Connecting(None) if self.lease.is_stale(cx.now) => {
                    info!("the stream was held too long unused: asking for another");
                    self.lease.give_back();
                    run.again = true;
                    run.stage = Stage::Leasing;
                }
                Stage::Creating(None) => {
                    if !cx.attached() || cx.budget.state(TransportSlot::Share) != SlotState::Empty {
                        return;
                    }
                    let create = Create::Transport {
                        direction: Direction::Send,
                    };
                    match cx.matcher.create(create) {
                        Ok((ticket, _)) => {
                            if let Err(error) = cx.budget.begin_create(TransportSlot::Share, ticket)
                            {
                                warn!("the share's transport: {error}");
                            }
                            run.stage = Stage::Creating(Some(ticket));
                        }
                        Err(error) => debug!("CreateTransport not sent: {error}"),
                    }
                    return;
                }
                Stage::Connecting(None) => {
                    if cx.attached() && self.key.is_some() {
                        self.open_engine(cx);
                    }
                    return;
                }
                Stage::Choosing
                | Stage::Creating(Some(_))
                | Stage::Connecting(Some(_))
                | Stage::Publishing
                | Stage::Opening
                | Stage::Live => return,
            }
        }
    }

    /// Opens the engine on the transport the node made, under a key id of its own, and connects
    /// the transport.
    fn open_engine(&mut self, cx: &mut Cx<'_>) {
        let id = SenderId(self.number());
        let wanted_sound = self.wanted_sound();
        let Some(run) = &self.run else {
            return;
        };
        let (Some((transport, parameters)), Some(capabilities), Some(stream_key), Some(size)) = (
            &run.transport,
            &self.router_capabilities,
            self.lease.key(),
            run.capture.size,
        ) else {
            return;
        };
        let registered = match cx.keys.register() {
            Ok(registered) => registered,
            Err(EngineKeyError::NotSending) => return,
            Err(error @ EngineKeyError::NoKid) => {
                self.end(Some(format!("no key for the share: {error}")), cx);
                return;
            }
        };
        let bitrates = self.bitrates(run, size);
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
                    tag: STREAM_TAG,
                    stream_key: Some(stream_key.as_str().to_owned()),
                },
            }),
            video: VideoParams {
                start_bitrate: bitrates.start,
                max_bitrate: bitrates.max,
                codec: run.codec,
            },
            audio: wanted_sound.as_ref().map(|_| AudioParams::default()),
        };
        let transport = *transport;
        let codec = run.codec;
        let opened = match cx.media.open_engine(id, params) {
            Ok(opened) => opened,
            Err(error) => {
                cx.keys.release(registered.engine);
                self.end(
                    Some(format!("the share's engine did not open: {error}")),
                    cx,
                );
                return;
            }
        };
        info!(%transport, kid = registered.kid, codec = codec.name(), "the share's engine is open");
        if let Some(run) = &mut self.run {
            run.sender = Some(Sender {
                id,
                kid: registered.engine,
                codec,
                rtp_parameters: opened.rtp_parameters,
                unpublished: true,
                started: false,
                paused: false,
                stats_due: None,
                error: None,
            });
            run.path = PathWatch::default();
            run.path.connecting(cx.now);
            run.sound.declared = wanted_sound.zip(opened.audio_rtp_parameters);
        }
        // Before its source can start: nothing is sealed that is not to be.
        self.settle_engine_pause(cx);
        if let Some(error) = opened.audio_error {
            self.lose_sound(&error);
        }
        let connect = Request::ConnectTransport {
            transport,
            transport_parameters: RemoteTransportParameters {
                dtls_parameters: opened.dtls_parameters,
            },
        };
        match cx.matcher.request(connect) {
            Ok(ticket) => {
                if let Some(run) = &mut self.run {
                    run.stage = Stage::Connecting(Some(ticket));
                }
            }
            Err(error) => self.end(Some(format!("the share's transport: {error}")), cx),
        }
    }

    /// Brings the engine's stream to the codec wanted, and a stream the node has not got to the
    /// node, in the place of the one it has.
    fn settle_codec(&mut self, cx: &mut Cx<'_>) {
        if !cx.attached() {
            return;
        }
        let Some(run) = &mut self.run else {
            return;
        };
        if !matches!(run.stage, Stage::Publishing | Stage::Opening | Stage::Live)
            || matches!(run.picture_node, Node::Asked { .. })
        {
            return;
        }
        let (Some(sender), Some((transport, _)), Some(stream_key)) =
            (&mut run.sender, &run.transport, self.lease.key())
        else {
            return;
        };
        if sender.codec != run.codec {
            match cx.media.set_codec(sender.id, run.codec) {
                Ok(rtp_parameters) => {
                    sender.codec = run.codec;
                    sender.rtp_parameters = rtp_parameters;
                    sender.unpublished = true;
                }
                Err(error) => {
                    warn!(
                        codec = run.codec.name(),
                        "the share's codec does not change: {error}"
                    );
                    run.failed.push(run.codec);
                    let stays = sender.codec;
                    self.turn_again = self.choose_again(cx) && !self.wants(stays);
                    if !self.turn_again
                        && let Some(run) = &mut self.run
                    {
                        run.codec = stays;
                    }
                    return;
                }
            }
        }
        if !sender.unpublished {
            return;
        }
        let (replaces, paused) = run.picture_node.live();
        let create = Create::Source {
            transport: *transport,
            kind: SourceType::Stream,
            rtp_parameters: sender.rtp_parameters.clone(),
            replaces,
            stream_key: Some(stream_key.clone()),
        };
        match cx.matcher.create(create) {
            Ok((ticket, _)) => {
                run.picture_node = Node::Asked {
                    ticket,
                    replaces,
                    paused,
                };
            }
            Err(error) => debug!("CreateSource not sent: {error}"),
        }
    }

    /// Builds the source of what is shared next once its capture runs, and puts it in the place of
    /// the running one once it is built. Only then the old capture goes.
    fn settle_next(&mut self, cx: &mut Cx<'_>) {
        let Some((run, next)) = self
            .run
            .as_ref()
            .and_then(|run| run.next.as_ref().map(|next| (run, next)))
        else {
            return;
        };
        match &next.source {
            None => {
                let codec = match next.choice {
                    EncoderChoice::Hardware => Some(run.codec),
                    EncoderChoice::Software => {
                        self.software_codec(next.options.codec, run.codec, cx)
                    }
                };
                let Some(codec) = codec else {
                    self.give_up_next(Some(NO_CODEC.into()), cx);
                    return;
                };
                let plan = self.source_plan(&next.capture, &next.options, codec, next.choice);
                if let Some(plan) = plan {
                    let built = self.build(plan, cx);
                    if let Some(next) = self.run.as_mut().and_then(|run| run.next.as_mut()) {
                        next.source = Some(built);
                    }
                }
            }
            Some(source) if source.ready => self.take_next(cx),
            Some(_) => {}
        }
    }

    fn take_next(&mut self, cx: &mut Cx<'_>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let Some(Next {
            capture,
            options,
            choice,
            source: Some(source),
            ..
        }) = run.next.take()
        else {
            return;
        };
        info!("the share goes on with what was chosen");
        let old = std::mem::replace(&mut run.capture, capture);
        if let Some(waiting) = run.source.take() {
            cx.media.drop_source(waiting.id);
        }
        if choice == EncoderChoice::Software {
            run.software = true;
            run.choice = choice;
            run.codec = source.plan.codec;
        }
        // What was lost may have been the old target's sound.
        run.sound.lost = false;
        match &run.sender {
            Some(sender) if sender.started => {
                told("its source", cx.media.replace_source(sender.id, source.id));
                run.given = Some(source.plan);
                run.in_doubt = if run.dead { 0 } else { IN_DOUBT };
                run.dead = false;
            }
            _ => run.source = Some(source),
        }
        cx.media.drop_capture(old.id);
        self.apply_options(options, cx);
        self.turn_again = true;
    }

    fn build(&mut self, plan: SourcePlan, cx: &mut Cx<'_>) -> Built {
        let id = SourceId(self.number());
        cx.media.build_source(id, &plan);
        Built {
            id,
            plan,
            ready: false,
            until: cx.now + BUILD_LIMIT,
        }
    }

    /// Has the source the share needs now built, and gives it to the engine.
    fn settle_source(&mut self, cx: &mut Cx<'_>) {
        let Some(run) = &self.run else {
            return;
        };
        let Some(plan) = self.source_plan(&run.capture, &run.options, run.codec, run.choice) else {
            return;
        };
        let does = !run.dead
            && run
                .given
                .as_ref()
                .is_some_and(|given| given.does_for(&plan));
        let fits = run
            .source
            .as_ref()
            .is_some_and(|source| source.plan.does_for(&plan) && source.plan.codec == plan.codec);
        if does || !fits {
            if let Some(source) = self.run.as_mut().and_then(|run| run.source.take()) {
                cx.media.drop_source(source.id);
            }
            if !does {
                let built = self.build(plan, cx);
                if let Some(run) = &mut self.run {
                    run.source = Some(built);
                }
            }
            return;
        }
        let Some(run) = &mut self.run else {
            return;
        };
        let Some(sender) = &mut run.sender else {
            return;
        };
        if !run.source.as_ref().is_some_and(|source| source.ready)
            || (!sender.started && (sender.unpublished || run.stage != Stage::Opening))
        {
            return;
        }
        let Some(source) = run.source.take() else {
            return;
        };
        if sender.started {
            told("its source", cx.media.replace_source(sender.id, source.id));
            run.in_doubt = if run.dead { 0 } else { IN_DOUBT };
        } else {
            told("its source", cx.media.start(sender.id, source.id));
            sender.started = true;
        }
        run.dead = false;
        run.given = Some(source.plan);
    }

    /// The sound the share is to carry. One that cannot be had is told of and counts as lost.
    fn wanted_sound(&mut self) -> Option<SoundMode> {
        let run = self.run.as_ref()?;
        if run.sound.lost {
            return None;
        }
        match plan::sound_mode(
            &run.options.sound,
            &run.capture.target,
            self.setup.platform,
            self.setup.pid,
        ) {
            Ok(mode) => mode,
            Err(reason) => {
                // What is declared is still to be ended: only the wish is gone.
                let declared = self.run.as_mut().and_then(|run| run.sound.declared.take());
                self.lose_sound(&reason);
                if let Some(run) = &mut self.run {
                    run.sound.declared = declared;
                }
                None
            }
        }
    }

    /// Brings the sound to what is wanted: declared at the engine, and a source of its own on the
    /// node beside the picture's. Another sound takes the old one's place on the node, whose close
    /// could otherwise still be under way when it is asked for a second sound of the stream.
    fn settle_sound(&mut self, cx: &mut Cx<'_>) {
        let placed = self.run.as_ref().is_some_and(|run| {
            run.picture_node != Node::None && !matches!(run.sound.node, Node::Asked { .. })
        });
        if !placed || !cx.attached() {
            return;
        }
        let wanted = self.wanted_sound();
        let Some(run) = &mut self.run else {
            return;
        };
        let (Some(sender), Some((transport, _)), Some(stream_key)) =
            (&run.sender, &run.transport, self.lease.key())
        else {
            return;
        };
        let declared = run.sound.declared.as_ref().map(|(mode, _)| mode);
        let (replaces, paused) = run.sound.node.live();
        if declared == wanted.as_ref() && (replaces.is_some() || wanted.is_none()) {
            return;
        }
        if declared.is_some() && declared != wanted.as_ref() {
            told("the end of its sound", cx.media.end_audio(sender.id));
            run.sound.declared = None;
        }
        let Some(mode) = wanted else {
            self.owed.extend(replaces.map(Owed::Close));
            run.sound.node = Node::None;
            return;
        };
        let rtp_parameters = match &run.sound.declared {
            Some((_, rtp_parameters)) => rtp_parameters.clone(),
            None => match cx.media.add_audio(sender.id, AudioParams::default()) {
                Ok(rtp_parameters) => rtp_parameters,
                Err(error) => {
                    self.owed.extend(replaces.map(Owed::Close));
                    run.sound.node = Node::None;
                    self.lose_sound(&error);
                    return;
                }
            },
        };
        run.sound.declared = Some((mode, rtp_parameters.clone()));
        let create = Create::Source {
            transport: *transport,
            kind: SourceType::StreamAudio,
            rtp_parameters,
            replaces,
            stream_key: Some(stream_key.clone()),
        };
        match cx.matcher.create(create) {
            Ok((ticket, _)) => {
                run.sound.node = Node::Asked {
                    ticket,
                    replaces,
                    paused,
                };
            }
            Err(error) => debug!("CreateSource not sent: {error}"),
        }
    }

    /// The person's pause goes to the node, which tells the viewers; the engine is paused for it
    /// too, so that nothing of the share takes room, and whenever there is no key to send under.
    fn settle_pause(&mut self, cx: &mut Cx<'_>) {
        if let Some(run) = &mut self.run
            && cx.attached()
        {
            let wanted = run.paused;
            for source in [&mut run.picture_node, &mut run.sound.node] {
                if let Node::Live { node, paused } = source
                    && *paused != wanted
                {
                    let request = Request::SetSourcePaused {
                        node: *node,
                        paused: wanted,
                    };
                    match cx.matcher.notify(request) {
                        Ok(()) => *paused = wanted,
                        Err(error) => debug!("SetSourcePaused not sent: {error}"),
                    }
                }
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

    /// Tells the interface the share's state when it changed. `Off` only once its engine is gone.
    fn say(&mut self) {
        let state = match &self.run {
            None if self.closing.is_empty() => ShareState::Off,
            None => return,
            Some(run) => match (&run.picture, run.stage) {
                (Some(picture), Stage::Live) => ShareState::Live {
                    paused: run.paused,
                    options: Some(run.options.clone()),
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
            self.out.push(ShareEvent::State(state));
        }
    }

    // ─── Ending and publishing anew ──────────────────────────────

    /// Ends the share, saying why if it was not the person's doing.
    fn end(&mut self, reason: Option<String>, cx: &mut Cx<'_>) {
        let Some(run) = self.run.take() else {
            return;
        };
        info!(?reason, "the share ends");
        self.unpublish(run, OnNode::All, true, cx);
        self.lease.give_back();
        if let Some(reason) = reason {
            self.out.push(ShareEvent::Notice(share_ended(reason)));
        }
        self.turn_again = true;
    }

    /// The stream cannot go on: the same capture under another one, unless that has happened too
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
        warn!(reason, "publishing the share anew");
        run.anew.push(cx.now);
        self.run = Some(self.republish(run, OnNode::All, cx));
        self.turn_again = true;
    }

    /// `run` as it is before its lease, its stream and engine gone. One whose capture is not there
    /// yet has neither.
    fn republish(&mut self, run: Run, on_node: OnNode, cx: &mut Cx<'_>) -> Run {
        let mut run = self.unpublish(run, on_node, false, cx);
        self.lease.give_back();
        if run.stage != Stage::Choosing {
            run.stage = Stage::Leasing;
            run.again = true;
        }
        run
    }

    /// Takes the share off the node and away from its engine, and with `captures` lets go of what
    /// it captures. In this order: the engine sends nothing more, the desktop no longer shows that
    /// it is captured, the node closes what it has, the engine closes.
    fn unpublish(&mut self, mut run: Run, on_node: OnNode, captures: bool, cx: &mut Cx<'_>) -> Run {
        if let Some(sender) = &run.sender
            && !sender.paused
        {
            told("its pause", cx.media.set_paused(sender.id, true));
        }
        if captures {
            for source in [
                run.source.take(),
                run.next.as_mut().and_then(|next| next.source.take()),
            ]
            .into_iter()
            .flatten()
            {
                cx.media.drop_source(source.id);
            }
            if !self.leaving {
                self.drop_captures(&run, cx);
            }
            run.next = None;
        }
        if on_node != OnNode::Nothing {
            let creating = match run.stage {
                Stage::Creating(ticket) => ticket,
                _ => None,
            };
            self.orphan = self.orphan.or(creating);
            if let Stage::Connecting(Some(ticket)) = run.stage {
                self.spent.insert(ticket);
            }
            for source in [run.sound.node, run.picture_node] {
                match source {
                    // It closes with the transport.
                    Node::Asked { ticket, .. } => {
                        self.spent.insert(ticket);
                    }
                    Node::Live { node, .. } if on_node == OnNode::All => {
                        self.owed.push(Owed::Close(node));
                    }
                    Node::Live { .. } | Node::None => {}
                }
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
        run.picture_node = Node::None;
        run.sound.node = Node::None;
        run.sound.declared = None;
        run.given = None;
        run.dead = false;
        run.in_doubt = 0;
        run.picture = None;
        run.stats = None;
        run
    }

    fn drop_captures(&self, run: &Run, cx: &mut Cx<'_>) {
        cx.media.drop_capture(run.capture.id);
        if let Some(next) = &run.next {
            cx.media.drop_capture(next.capture.id);
        }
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

    /// The leave begins: nothing more is sent or captured. No share starts from here on.
    pub fn silence(&mut self, cx: &mut Cx<'_>) {
        if self.leaving {
            return;
        }
        self.leaving = true;
        self.settle_engine_pause(cx);
        if let Some(run) = &self.run {
            self.drop_captures(run, cx);
        }
    }

    /// Takes the share off the node and gives its stream back, after `silence`. Returns the
    /// CloseTransport's ticket, to wait for.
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
        let next = run.and_then(|run| run.next.as_ref());
        [
            self.lease.deadline(),
            self.held.as_ref().map(|(at, _)| *at),
            run.and_then(|run| run.capture.until),
            next.and_then(|next| next.capture.until),
            run.and_then(|run| run.source.as_ref()?.late_at()),
            next.and_then(|next| next.source.as_ref()?.late_at()),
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
        let answer = self.lease.tick(now);
        self.lease_answered(answer, cx);
        if self.held.as_ref().is_some_and(|(at, _)| now >= *at)
            && let Some((_, notice)) = self.held.take()
        {
            self.out.push(ShareEvent::Notice(notice));
        }
        let due = |at: Option<Instant>| at.is_some_and(|at| now >= at);
        if let Some(run) = &self.run {
            if due(run.capture.until) && run.capture.ended.is_some() {
                self.end(Some(WENT_AWAY.into()), cx);
            } else if due(run.capture.until) {
                self.end(Some("nothing could be captured".into()), cx);
            } else if due(run.next.as_ref().and_then(|next| next.capture.until)) {
                self.give_up_next(Some("what was chosen could not be captured".into()), cx);
            }
        }
        while let Some(source) = self.late_source(now) {
            warn!("a source takes too long to build: it counts as failed");
            cx.media.drop_source(source);
            self.source_built(source, Err(NOT_BUILT.into()), cx);
        }
        let stalled = self
            .run
            .as_ref()
            .and_then(|run| run.sender.as_ref())
            .is_some_and(|sender| due(sender.stats_due));
        if stalled {
            self.publish_anew("the share's engine stopped answering", cx);
        }
        if self.closing.iter().any(|closing| now >= closing.until) {
            warn!("the share's engine did not close in time: it is left behind");
            self.release(|closing| now >= closing.until, cx);
        }
        self.drive(cx);
    }

    /// A source that should have been built by `now`.
    fn late_source(&self, now: Instant) -> Option<SourceId> {
        let run = self.run.as_ref()?;
        let next = run.next.as_ref().and_then(|next| next.source.as_ref());
        [run.source.as_ref(), next]
            .into_iter()
            .flatten()
            .find(|source| source.late_at().is_some_and(|at| now >= at))
            .map(|source| source.id)
    }

    /// What is to go out on the event socket, in order. Asked for only while it is up.
    pub fn take_requests(&mut self) -> Vec<StreamRequest> {
        self.lease.take_requests()
    }

    /// `request` could not be sent. Those after it are put back before it, the last one first.
    pub fn put_back(&mut self, request: StreamRequest) {
        self.lease.put_back(request);
    }

    pub fn take_events(&mut self) -> Vec<ShareEvent> {
        std::mem::take(&mut self.out)
    }

    /// The engine sending now: another one after the share was published anew.
    pub fn sender(&self) -> Option<SenderId> {
        self.run.as_ref()?.sender.as_ref().map(|sender| sender.id)
    }

    /// The engine's last statistics.
    pub fn stats(&self) -> Option<&Stats> {
        self.run.as_ref()?.stats.as_ref()
    }

    /// Whether the engine takes part of the uplink: its transport connected, and it is not paused,
    /// by the person or for want of a key.
    pub fn sends(&self) -> bool {
        self.run.as_ref().is_some_and(|run| {
            let running = run.sender.as_ref().is_some_and(|sender| !sender.paused);
            running && run.path.flow() != Flow::Waiting
        })
    }

    /// Whether the share sends sound.
    pub fn has_sound(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| matches!(run.sound.node, Node::Live { .. }))
    }

    /// For the next stay: what lets the desktop's dialog be left out.
    pub fn restore_token(&self) -> Option<&str> {
        self.restore_token.as_deref()
    }

    /// How the share's media stands, for whether an outage is over. One that is not up to its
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
