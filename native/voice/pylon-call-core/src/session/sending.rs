// Our share and our camera inside the call's session: what the session hears is handed to them,
// and what they ask for goes out.
//
// The two state machines (`share`, `camera`) decide; their media sides (`Sides`) hold the
// captures, the devices and the engines. Here they are brought together with the division of the
// uplink, the lists an interface picks from and our own previews. Every entry into one of the
// machines goes through `share` or `camera`, which give it the session's matcher, its transports
// and its keys; what depends on both of them afterwards is brought up to date once a turn, by
// `settle`.
//
// Three queues meet in the session's loop. The event socket is read first, then the voice socket,
// then the media sides: when a move is confirmed on the event socket and the node's `Closed` waits
// behind it, the move is heard first. What goes out is ordered the other way round: a turn's
// requests to the node before its requests to the backend, so that a stopped share's sources are
// closed before its stream is given back.

use std::{
    collections::VecDeque,
    future::pending,
    net::SocketAddr,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use pylon_call_api::{Notice, ShareState, SinkId, VideoSource};
use pylon_media::{Event, MicStats};
use pylon_voice_e2ee::SendingKey;
use pylon_voice_signal::{
    ChannelCodecs, LocalId, Outcome, RequestMatcher, ServerMessage, Settled, Snowflake, Ticket,
    events::EventFrame,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::{debug, warn};

use crate::{
    CallCommand, CallEvent, CallEventSink, SenderStats, SendingStats,
    camera::{self, Camera, CameraInput, live::LiveCameraMedia},
    dial,
    e2ee::Call,
    emit,
    media::{Media, PreviewNews},
    path::Flow,
    pickers::{Found, List, LookId, Pickers, live::LiveLooks},
    preview::{Previews, Sent, live::LivePreview},
    settings::VideoSettings,
    share::{
        self, Share, ShareSetup, lease::StreamRequest, live::LiveShareMedia, source::ShareInput,
    },
    timers::{Timer, next_report},
    transports::TransportBudget,
    uplink::{Sending as Senders, SendingCamera, SendingShare, Uplink},
};

/// How often what we send is reported.
const REPORT_EVERY: Duration = Duration::from_secs(1);

/// What lets the desktop's dialog be left out, from one stay to the next while the process lives.
static RESTORE_TOKEN: Mutex<Option<String>> = Mutex::new(None);

/// News of a media side.
#[derive(Debug)]
pub enum SendingInput {
    Share(ShareInput),
    Camera(CameraInput),
    Look(LookId, Found),
}

/// The captures, devices and engines, and the looks at the system, with what each of them tells.
/// One set for each stay: the numbers in their news start again with each.
pub struct Sides {
    pub share: LiveShareMedia,
    pub share_news: UnboundedReceiver<ShareInput>,
    pub camera: LiveCameraMedia,
    pub camera_news: UnboundedReceiver<CameraInput>,
    pub looks: LiveLooks,
    pub found: UnboundedReceiver<(LookId, Found)>,
}

impl Sides {
    /// Those of this machine. Asks the GPU at once, on a thread, what it encodes: a share that
    /// starts before it has answered is encoded on the CPU for its whole life.
    pub fn new() -> Self {
        Self::with_share(LiveShareMedia::new())
    }

    pub fn with_share(
        (share, share_news): (LiveShareMedia, UnboundedReceiver<ShareInput>),
    ) -> Self {
        let (camera, camera_news) = LiveCameraMedia::new();
        let (looks, found) = LiveLooks::new();
        Self {
            share,
            share_news,
            camera,
            camera_news,
            looks,
            found,
        }
    }

    /// Those of the tests: nothing asks a GPU.
    #[cfg(test)]
    pub fn on_the_cpu() -> Self {
        Self::with_share(crate::share::tests::on_the_cpu(None))
    }

    /// Whether nothing is captured, encoded, opened or closed any more.
    fn is_at_rest(&self) -> bool {
        self.share.is_at_rest() && self.camera.is_at_rest()
    }
}

/// What a stay sends with.
pub struct Setup {
    pub sides: Sides,
    pub video: VideoSettings,
    /// Whether test patterns and the drawn camera are taken.
    pub test_sources: bool,
    pub ui: Option<CallEventSink>,
    /// Our own client id.
    pub client: u64,
    /// Diagnostic: the address our media goes to instead of the node's (a relay).
    pub media_via: Option<SocketAddr>,
}

#[cfg(test)]
impl Setup {
    /// For a session that sends no video.
    pub fn for_tests() -> Self {
        Self {
            sides: Sides::on_the_cpu(),
            video: VideoSettings::default(),
            test_sources: false,
            ui: None,
            client: 100,
            media_via: None,
        }
    }
}

/// The parts of the session an entry works with.
pub struct Cx<'a> {
    pub now: Instant,
    pub matcher: &'a mut RequestMatcher,
    pub budget: &'a mut TransportBudget,
    pub call: &'a mut Call,
    pub media: &'a mut Media,
}

/// See the head of this file. One for the whole stay.
pub struct Sending {
    sides: Sides,
    share: Share,
    camera: Camera,
    uplink: Uplink,
    pickers: Pickers,
    previews: Previews,
    /// The video output the previews are on.
    output: Option<u64>,
    ui: Option<CallEventSink>,
    media_via: Option<SocketAddr>,
    /// What was asked of the share and the camera before the call could take it the first time.
    early: VecDeque<CallCommand>,
    begun: bool,
    /// A share or a camera was asked for: until then nothing of this has anything to send.
    used: bool,
    /// An entry since the last flush may have left requests in the matcher.
    unsent: bool,
    /// Whether the event socket takes requests.
    events_up: bool,
    /// When what we send is next reported, while there is an engine.
    report_at: Option<Instant>,
}

impl Sending {
    pub fn new(setup: Setup) -> Self {
        let Setup {
            sides,
            video,
            test_sources,
            ui,
            client,
            media_via,
        } = setup;
        let limits = ShareSetup::new(
            video.share_max_bitrate_kbps,
            video.software_only,
            test_sources,
        );
        let token = RESTORE_TOKEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Self {
            sides,
            share: Share::new(limits, token),
            camera: Camera::new(video.camera_device, test_sources),
            uplink: Uplink::default(),
            pickers: Pickers::default(),
            previews: Previews::new(client),
            output: None,
            ui,
            media_via,
            early: VecDeque::new(),
            begun: false,
            used: false,
            unsent: false,
            events_up: true,
            report_at: None,
        }
    }

    // ─── Entries into the machines ───────────────────────────────

    fn share<T>(
        &mut self,
        cx: &mut Cx<'_>,
        entry: impl FnOnce(&mut Share, &mut share::Cx<'_>) -> T,
    ) -> T {
        self.unsent |= self.used;
        let mut cx = share::Cx {
            now: cx.now,
            matcher: cx.matcher,
            budget: cx.budget,
            keys: cx.call,
            media: &mut self.sides.share,
        };
        entry(&mut self.share, &mut cx)
    }

    fn camera<T>(
        &mut self,
        cx: &mut Cx<'_>,
        entry: impl FnOnce(&mut Camera, &mut camera::Cx<'_>) -> T,
    ) -> T {
        self.unsent |= self.used;
        let mut cx = camera::Cx {
            now: cx.now,
            matcher: cx.matcher,
            budget: cx.budget,
            keys: cx.call,
            media: &mut self.sides.camera,
        };
        entry(&mut self.camera, &mut cx)
    }

    /// Whether requests may wait in the matcher for a flush since this was last asked.
    pub fn take_unsent(&mut self) -> bool {
        std::mem::take(&mut self.unsent)
    }

    // ─── What is asked for ───────────────────────────────────────

    /// A command of the host for the share, the camera or what belongs to them. One for the share
    /// or the camera that comes before the call can take any is kept until it can (`next_early`).
    pub fn command(&mut self, command: CallCommand, cx: &mut Cx<'_>) {
        let now = cx.now;
        match command {
            CallCommand::SetVideo(video) => {
                self.share
                    .set_limits(video.share_max_bitrate_kbps, video.software_only);
                self.camera(cx, |camera, cx| camera.set_device(video.camera_device, cx));
            }
            CallCommand::SetPreview { source, on } => self.previews.want(source, on),
            CallCommand::ListShareSources(on) => self.list(List::ShareSources, on, now),
            CallCommand::ListSoundApps(on) => self.list(List::SoundApps, on, now),
            CallCommand::ListCameras(on) => self.list(List::Cameras, on, now),
            command if !self.begun => self.early.push_back(command),
            CallCommand::StartShare(request) => {
                self.used = true;
                self.share(cx, |share, cx| share.start(request, cx));
            }
            CallCommand::RetuneShare(options) => {
                self.share(cx, |share, cx| share.retune(options, cx));
            }
            CallCommand::PauseShare(on) => self.share(cx, |share, cx| share.pause(on, cx)),
            CallCommand::StopShare => self.share(cx, |share, cx| share.stop(cx)),
            CallCommand::StartCamera => {
                self.used = true;
                self.camera(cx, |camera, cx| camera.start(cx));
            }
            CallCommand::PauseCamera(on) => self.camera(cx, |camera, cx| camera.pause(on, cx)),
            CallCommand::StopCamera => self.camera(cx, |camera, cx| camera.stop(cx)),
            other => warn!(command = ?other, "not a command for what we send"),
        }
    }

    /// The oldest command kept from before the call could take it, once it can: `ready` says that
    /// the session is ready and may send.
    pub fn next_early(&mut self, ready: bool) -> Option<CallCommand> {
        self.begun |= ready;
        if !self.begun {
            return None;
        }
        self.early.pop_front()
    }

    fn list(&mut self, list: List, on: bool, now: Instant) {
        self.pickers.ask(list, on, now, &mut self.sides.looks);
    }

    // ─── What the session hears ──────────────────────────────────

    pub fn set_router_capabilities(&mut self, capabilities: &Value, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| {
            share.set_router_capabilities(capabilities.clone(), cx);
        });
        self.camera(cx, |camera, cx| {
            camera.set_router_capabilities(capabilities.clone(), cx);
        });
    }

    /// The channel we are in, as confirmed. Another one than before ends what we send.
    pub fn set_channel(&mut self, channel: &Snowflake, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.set_channel(channel, cx));
        self.camera(cx, |camera, cx| camera.set_channel(channel, cx));
    }

    pub fn set_codecs(&mut self, codecs: Option<&ChannelCodecs>, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.set_codecs(codecs, cx));
        self.camera(cx, |camera, cx| camera.set_codecs(codecs, cx));
    }

    pub fn sending_key(&mut self, key: Option<&SendingKey>, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.sending_key(key.cloned(), cx));
        self.camera(cx, |camera, cx| camera.sending_key(key.cloned(), cx));
    }

    pub fn media_ready(&mut self, ready: bool, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.media_ready(ready, cx));
        self.camera(cx, |camera, cx| camera.media_ready(ready, cx));
    }

    /// Frames are sealed under a new key: viewers need a key frame of each.
    pub fn send_key_frames(&mut self, cx: &mut Cx<'_>) {
        for source in [VideoSource::Screen, VideoSource::Camera] {
            self.send_key_frame(source, cx);
        }
    }

    fn send_key_frame(&mut self, source: VideoSource, cx: &mut Cx<'_>) {
        match source {
            VideoSource::Screen => self.share(cx, |share, cx| share.send_key_frame(cx)),
            VideoSource::Camera => self.camera(cx, |camera, cx| camera.send_key_frame(cx)),
        }
    }

    /// `Closed`: some of it may be our sources.
    pub fn closed(&mut self, nodes: &[LocalId], cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.closed(nodes, cx));
        self.camera(cx, |camera, cx| camera.closed(nodes, cx));
    }

    /// A settled request: false when it is neither the share's nor the camera's. Neither ever ends
    /// the voice session.
    pub fn settled(&mut self, settled: &Settled, cx: &mut Cx<'_>) -> bool {
        let rerouted = self.media_via.and_then(|via| rerouted(settled, via));
        let settled = rerouted.as_ref().unwrap_or(settled);
        self.share(cx, |share, cx| share.settled(settled, cx))
            || self.camera(cx, |camera, cx| camera.settled(settled, cx))
    }

    /// A frame of the event socket: false when it is not about our own stream.
    pub fn event_answer(&mut self, frame: &EventFrame, cx: &mut Cx<'_>) -> bool {
        self.share(cx, |share, cx| share.event_answer(frame, cx))
    }

    /// The session is ready, or was resumed: what waited for a socket goes out.
    pub fn attached(&mut self, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.tick(cx));
        self.camera(cx, |camera, cx| camera.tick(cx));
    }

    /// The voice session is over: the engines go, what is captured stays, and both are published
    /// anew in the next session, under the keys the call has kept.
    pub fn session_ended(&mut self, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.session_ended(cx));
        self.camera(cx, |camera, cx| camera.session_ended(cx));
        let (key, ready) = cx.call.sending();
        self.sending_key(key.as_ref(), cx);
        self.media_ready(ready, cx);
    }

    /// The network came back: the paths are checked at once. Whether there is one.
    pub fn restart_paths(&mut self, cx: &mut Cx<'_>) -> bool {
        let share = self.share(cx, |share, cx| share.restart_path(cx));
        let camera = self.camera(cx, |camera, cx| camera.restart_path(cx));
        share || camera
    }

    /// Whether the event socket is up: what goes out on it waits while it is not.
    pub fn set_events_up(&mut self, up: bool) {
        self.events_up = up;
    }

    pub fn mic_stats(&mut self, stats: &MicStats, now: Instant) {
        self.uplink.mic_stats(stats, now);
    }

    /// The next news of the media sides. Cancel-safe.
    pub async fn next(&mut self) -> SendingInput {
        let sides = &mut self.sides;
        tokio::select! {
            Some(input) = sides.share_news.recv() => SendingInput::Share(input),
            Some(input) = sides.camera_news.recv() => SendingInput::Camera(input),
            Some((id, found)) = sides.found.recv() => SendingInput::Look(id, found),
            else => pending().await,
        }
    }

    pub fn input(&mut self, input: SendingInput, cx: &mut Cx<'_>) {
        let now = cx.now;
        match input {
            SendingInput::Share(input) => {
                if let ShareInput::Engine(sender, event) = &input
                    && let Event::Stats(stats) = &**event
                {
                    self.uplink.share_stats(*sender, stats, now);
                }
                self.share(cx, |share, cx| share.input(input, cx));
            }
            SendingInput::Camera(input) => {
                if let CameraInput::Engine(sender, event) = &input
                    && let Event::Stats(stats) = &**event
                {
                    self.uplink.camera_stats(*sender, stats, now);
                }
                self.camera(cx, |camera, cx| camera.input(input, cx));
            }
            SendingInput::Look(id, found) => {
                if let Some(followed) = self.pickers.found(id, found, now) {
                    self.share(cx, |share, cx| {
                        share.followed(followed.since, followed.window, cx);
                    });
                }
            }
        }
    }

    /// What the decoder of one of our previews tells.
    pub fn preview_news(&mut self, news: PreviewNews, cx: &mut Cx<'_>) {
        match news {
            PreviewNews::KeyFrameWanted(sink) => {
                if let Some(source) = self.previews.source_of(sink) {
                    self.send_key_frame(source, cx);
                }
            }
            PreviewNews::Failed(sink) => {
                let mut view = LivePreview {
                    share: &self.sides.share,
                    camera: &self.sides.camera,
                    video: cx.media.watching(),
                };
                if !self.previews.sink_failed(sink, &mut view) {
                    debug!(sink = sink.0, "a preview that is gone failed");
                }
            }
        }
    }

    // ─── Time ────────────────────────────────────────────────────

    pub fn deadline(&self, timer: Timer) -> Option<Instant> {
        match timer {
            Timer::Share => self.share.deadline(),
            Timer::Camera => self.camera.deadline(),
            Timer::Lists => self.pickers.deadline(),
            Timer::Uplink => [self.uplink.deadline(), self.report_at]
                .into_iter()
                .flatten()
                .min(),
            _ => None,
        }
    }

    pub fn tick(&mut self, timer: Timer, cx: &mut Cx<'_>) {
        match timer {
            Timer::Share => self.share(cx, |share, cx| share.tick(cx)),
            Timer::Camera => self.camera(cx, |camera, cx| camera.tick(cx)),
            Timer::Lists => self.pickers.tick(cx.now, &mut self.sides.looks),
            Timer::Uplink => {
                self.divide(cx);
                if let Some(due) = self.report_at.filter(|at| cx.now >= *at) {
                    self.report_at = Some(next_report(due, cx.now, REPORT_EVERY));
                    self.report();
                }
            }
            _ => {}
        }
    }

    /// Tells the engines their parts of the uplink, if it is time to divide it.
    fn divide(&mut self, cx: &mut Cx<'_>) {
        let due = self.uplink.tick(cx.now);
        if let Some(bps) = due.share_bps {
            let alone = self.uplink.share_alone();
            self.share(cx, |share, cx| share.set_cap(bps, alone, cx));
        }
        if let Some(caps) = due.camera {
            self.camera(cx, |camera, cx| camera.set_caps(caps, cx));
        }
    }

    fn report(&self) {
        let stats = self.uplink.stats(self.share.sender(), self.camera.sender());
        emit(self.uplink.line(&stats));
        emit(json!({
            "event": "sending",
            "share": stats.share.as_deref().map(sender_line),
            "camera": stats.camera.as_deref().map(sender_line),
        }));
        self.tell(CallEvent::Sending(stats));
    }

    // ─── Once a turn ─────────────────────────────────────────────

    /// Brings what depends on both machines up to date with what this turn changed: the window
    /// followed, the previews, who shares the uplink; and says what there is to say.
    pub fn settle(&mut self, mic: pylon_voice_audio::Profile, cx: &mut Cx<'_>) {
        let now = cx.now;
        self.pickers
            .follow(self.share.followed_window(), now, &mut self.sides.looks);
        self.settle_previews(cx.media);

        let senders = Senders {
            mic,
            share: self.sending_share(),
            camera: self.sending_camera(),
        };
        self.uplink.set_sending(senders, now);
        self.divide(cx);

        let sends = self.share.sender().is_some() || self.camera.sender().is_some();
        if sends && self.report_at.is_none() {
            self.report_at = Some(now + REPORT_EVERY);
        } else if !sends && self.report_at.take().is_some() {
            self.tell(CallEvent::Sending(SendingStats::default()));
        }
        self.say();
    }

    fn sending_share(&self) -> Option<SendingShare> {
        let sender = self.share.sender().filter(|_| self.share.sends())?;
        Some(SendingShare {
            sender,
            sound: self.share.has_sound(),
            limit_bps: self.share.limit_bps()?,
        })
    }

    fn sending_camera(&self) -> Option<SendingCamera> {
        let sender = self.camera.sender().filter(|_| self.camera.sends())?;
        Some(SendingCamera {
            sender,
            one_layer: self.camera.one_layer(),
        })
    }

    fn settle_previews(&mut self, media: &mut Media) {
        let output = media.output();
        let mut view = LivePreview {
            share: &self.sides.share,
            camera: &self.sides.camera,
            video: media.watching(),
        };
        if output != self.output {
            self.output = output;
            self.previews.output(output.is_some(), &mut view);
        }
        let sent = Sent::of(self.share.sender(), self.share.stats());
        let share = self.previews.settle(VideoSource::Screen, sent, &mut view);
        let sent = Sent::of(self.camera.sender(), self.camera.stats());
        let camera = self.previews.settle(VideoSource::Camera, sent, &mut view);
        self.share.set_preview(share);
        self.camera.set_preview(camera);
    }

    /// Hands on what the machines and the lists have to say.
    fn say(&mut self) {
        let share = self.share.take_events().into_iter().map(CallEvent::from);
        let camera = self.camera.take_events().into_iter().map(CallEvent::from);
        let events: Vec<CallEvent> = share
            .chain(camera)
            .chain(self.pickers.take_events())
            .collect();
        for event in events {
            match &event {
                CallEvent::Share(state) => emit(state_line("share_state", state)),
                CallEvent::Camera(state) => emit(state_line("camera_state", state)),
                CallEvent::Notice(notice) => emit(notice_line(notice)),
                _ => {}
            }
            self.tell(event);
        }
    }

    fn tell(&self, event: CallEvent) {
        if let Some(ui) = &self.ui {
            ui(event);
        }
    }

    /// What is to go out on the event socket now, in order.
    pub fn take_requests(&mut self) -> VecDeque<StreamRequest> {
        if !self.events_up {
            return VecDeque::new();
        }
        self.share.take_requests().into()
    }

    /// The first of `requests` could not be sent, so none after it was: they wait until the event
    /// socket is up again, which it says.
    pub fn put_back(&mut self, requests: VecDeque<StreamRequest>) {
        self.events_up = false;
        for request in requests.into_iter().rev() {
            self.share.put_back(request);
        }
    }

    /// Which of what we send is not flowing. It holds up no outage and begins none: a share or a
    /// camera whose path is dead comes back or ends by itself, and never takes the call with it.
    pub fn out(&self) -> Vec<&'static str> {
        [("share", self.share.flow()), ("camera", self.camera.flow())]
            .into_iter()
            .filter(|(_, flow)| *flow != Flow::Flowing)
            .map(|(name, _)| name)
            .collect()
    }

    #[cfg(test)]
    pub fn machines(&self) -> (&Share, &Camera) {
        (&self.share, &self.camera)
    }

    // ─── Leaving ─────────────────────────────────────────────────

    /// The leave begins: nothing more is sent, captured, shown or listed.
    pub fn silence(&mut self, cx: &mut Cx<'_>) {
        self.early.clear();
        self.share(cx, |share, cx| share.silence(cx));
        self.camera(cx, |camera, cx| camera.silence(cx));
        self.pickers.stop(cx.now, &mut self.sides.looks);
        let mut view = LivePreview {
            share: &self.sides.share,
            camera: &self.sides.camera,
            video: cx.media.watching(),
        };
        self.previews.output(false, &mut view);
        self.output = None;
    }

    /// Takes both off the node, after `silence`: the tickets of their transports' closes.
    pub fn shutdown(&mut self, cx: &mut Cx<'_>) -> Vec<Ticket> {
        let share = self.share(cx, |share, cx| share.shutdown(cx));
        let camera = self.camera(cx, |camera, cx| camera.shutdown(cx));
        if let Some(token) = self.share.restore_token() {
            *RESTORE_TOKEN.lock().unwrap_or_else(PoisonError::into_inner) = Some(token.to_owned());
        }
        share.into_iter().chain(camera).collect()
    }

    /// Whether everything that was sent with is closed: the engines, and the captures and devices,
    /// whose ends the desktop hears of. A call that never sent has nothing to wait for.
    pub fn is_over(&self) -> bool {
        let closing = self.share.is_closing() || self.camera.is_closing();
        !self.used || (!closing && self.sides.is_at_rest())
    }

    /// The wait for that is over, whatever has closed by now.
    pub fn end(&mut self, cx: &mut Cx<'_>) {
        self.share(cx, |share, cx| share.tick(cx));
        self.camera(cx, |camera, cx| camera.tick(cx));
        if self.report_at.take().is_some() {
            self.tell(CallEvent::Sending(SendingStats::default()));
        }
        self.say();
    }
}

/// `settled` with a transport's media sent to `via`; `None` when it makes no transport.
fn rerouted(settled: &Settled, via: SocketAddr) -> Option<Settled> {
    let Outcome::Answered(ServerMessage::Transport {
        transport,
        parameters,
    }) = &settled.outcome
    else {
        return None;
    };
    let answer = ServerMessage::Transport {
        transport: *transport,
        parameters: dial::media_via(parameters, Some(via)),
    };
    Some(Settled {
        outcome: Outcome::Answered(answer),
        ..settled.clone()
    })
}

fn state_line(event: &str, state: &ShareState) -> Value {
    match state {
        ShareState::Off => json!({ "event": event, "state": "off" }),
        ShareState::Starting => json!({ "event": event, "state": "starting" }),
        ShareState::Live {
            paused,
            options,
            preview,
            codec,
            hardware,
            width,
            height,
        } => json!({
            "event": event,
            "state": "live",
            "paused": paused,
            "fps": options.as_ref().map(|options| options.fps),
            "preview": preview.map(|SinkId(id)| id),
            "codec": codec,
            "hardware": hardware,
            "width": width,
            "height": height,
        }),
    }
}

fn notice_line(notice: &Notice) -> Value {
    let (what, source, reason) = match notice {
        Notice::ShareEnded { source, reason } => ("ended", *source, reason.as_deref()),
        Notice::ShareUnchanged { source, reason } => ("unchanged", *source, Some(&**reason)),
        Notice::ShareSoundLost(reason) => ("sound_lost", VideoSource::Screen, Some(&**reason)),
        other => return json!({ "event": "notice", "text": format!("{other:?}") }),
    };
    let source = match source {
        VideoSource::Screen => "share",
        VideoSource::Camera => "camera",
    };
    json!({ "event": "notice", "what": what, "source": source, "reason": reason })
}

fn sender_line(sender: &SenderStats) -> Value {
    json!({
        "codec": sender.codec,
        "encoder": sender.encoder,
        "width": sender.width,
        "height": sender.height,
        "divisor": sender.frame_rate_divisor,
        "frames_sent": sender.frames_sent,
        "bitrate_bps": sender.bitrate_bps,
        "sent_bps": sender.sent_bps,
        "estimate_bps": sender.estimate_bps,
        "cap_bps": sender.cap_bps,
        "shed": sender.shed,
        "rtt_ms": sender.rtt_ms,
        "loss_fraction": sender.loss_fraction,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transport_the_node_made_is_reached_through_the_relay_and_no_other_answer_changes() {
        let via: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        let settled = |answer: Value| {
            let mut matcher = RequestMatcher::default();
            let ticket = matcher.sync().unwrap();
            Settled {
                ticket,
                request: "CreateTransport",
                outcome: Outcome::Answered(serde_json::from_value(answer).unwrap()),
            }
        };
        let made = settled(json!({ "Transport": { "transport": 3, "parameters": {
            "id": "t",
            "ice_candidates": [{ "address": "203.0.113.7", "port": 40000, "protocol": "udp" }],
        }}}));
        let Some(Settled {
            ticket,
            outcome: Outcome::Answered(ServerMessage::Transport { parameters, .. }),
            ..
        }) = rerouted(&made, via)
        else {
            panic!("the transport's answer is not rerouted");
        };
        assert_eq!(ticket, made.ticket);
        assert_eq!(
            parameters,
            json!({ "id": "t", "ice_candidates": [
                { "address": "127.0.0.1", "port": 5555, "protocol": "udp" }
            ]})
        );
        let connected = settled(json!({ "TransportConnected": { "transport": 3 } }));
        assert_eq!(rerouted(&connected, via), None);
    }

    #[test]
    fn the_lines_say_which_encoder_a_live_share_has_and_why_one_ended() {
        let live = ShareState::Live {
            paused: false,
            options: None,
            preview: Some(SinkId(7)),
            codec: "H264High".into(),
            hardware: false,
            width: 1920,
            height: 1080,
        };
        let line = state_line("share_state", &live);
        assert_eq!(line["event"], "share_state");
        assert_eq!(line["state"], "live");
        assert_eq!(line["hardware"], false);
        assert_eq!(line["preview"], 7);
        // One that is not live has no encoder to speak of.
        let starting = state_line("share_state", &ShareState::Starting);
        assert_eq!(starting["hardware"], Value::Null);
        let ended = notice_line(&Notice::ShareEnded {
            source: VideoSource::Camera,
            reason: Some("unplugged".into()),
        });
        assert_eq!(
            ended,
            json!({ "event": "notice", "what": "ended", "source": "camera", "reason": "unplugged" })
        );
    }
}
