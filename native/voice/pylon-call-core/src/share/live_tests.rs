// The share's state machine with its real media side, against the scripted server of this module's
// parent: test patterns and real encoders in real engines, without a capture and without a node.
// The engines call at a socket that never answers, so they never connect and their sources never
// run: what is made, given to an engine, taken back and ended is real, no picture is sent.
//
// Whatever has to be late or stuck here waits at a `Gate` that the test opens, not for a time.

use std::{
    net::UdpSocket,
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, ThreadId},
};

use pylon_media::{
    Degrade, FrameSink, Source, SourceControl,
    audio::{AudioControl, AudioFrameSink, AudioSource, ToneAudioSource},
    video,
};
use tokio::sync::mpsc::{UnboundedReceiver, error::TryRecvError, unbounded_channel};

use super::*;
use crate::share::live::{Capture, Line, LiveShareMedia, News, System, hand_on, this_machine};

/// The same toward a stand-in for the node: its engines connect and its sources run.
#[path = "live_loopback_tests.rs"]
mod loopback;

/// The longest a test waits for something that should come at once.
const SOON: Duration = Duration::from_secs(10);

const NOTHING: [&str; 0] = [];

// ─── What a test puts in the place of a piece of the machine ─────

/// Holds up whoever comes to it until it is opened.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
    came: AtomicUsize,
}

impl Gate {
    fn pass(&self) {
        self.came.fetch_add(1, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.changed.wait(open).unwrap();
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }

    /// Until somebody has come to it.
    fn reached(&self) {
        soon("somebody at the gate", || {
            self.came.load(Ordering::SeqCst) > 0
        });
    }
}

fn soon(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < deadline, "not within {SOON:?}: {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// What was made of something, numbered from 0, and which of it ended on which thread.
#[derive(Default)]
struct Count {
    made: AtomicUsize,
    ended: Mutex<Vec<(usize, ThreadId)>>,
    /// What each source was told gives way first.
    degrades: Mutex<Vec<(usize, Degrade)>>,
}

impl Count {
    fn one(self: &Arc<Self>) -> Counted {
        Counted(self.clone(), self.made.fetch_add(1, Ordering::SeqCst))
    }

    fn there(&self) -> usize {
        self.made.load(Ordering::SeqCst) - self.ended.lock().unwrap().len()
    }

    /// The numbers of those that ended, in that order.
    fn ended(&self) -> Vec<usize> {
        let ended = self.ended.lock().unwrap();
        ended.iter().map(|(number, _)| *number).collect()
    }
}

struct Counted(Arc<Count>, usize);

impl Drop for Counted {
    fn drop(&mut self) {
        let here = thread::current().id();
        self.0.ended.lock().unwrap().push((self.1, here));
    }
}

/// A source that is counted.
struct CountedSource {
    source: Box<dyn Source>,
    counted: Counted,
}

impl Source for CountedSource {
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        self.source.run(sink, control);
    }

    fn set_degrade(&mut self, degrade: Degrade) {
        let Counted(count, number) = &self.counted;
        count.degrades.lock().unwrap().push((*number, degrade));
        self.source.set_degrade(degrade);
    }
}

/// Sound that does something where it is dropped. One given to an engine that is not connected is
/// dropped by the engine's own thread.
struct Sound<F: FnMut() + Send>(F);

impl<F: FnMut() + Send> AudioSource for Sound<F> {
    fn run(&mut self, _sink: AudioFrameSink, _control: &AudioControl) {}
}

impl<F: FnMut() + Send> Drop for Sound<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// The desktop's dialog as a test plays it: open until the test says something in its place.
#[derive(Default)]
struct Dialog {
    news: Mutex<Option<News>>,
    stopped: AtomicBool,
    captures: Arc<Count>,
    /// The end of the capture's thread, which dropping the capture waits for.
    ends: Gate,
}

impl Dialog {
    fn say(&self, news: CaptureNews) {
        self.news.lock().unwrap().as_ref().expect("no dialog")(news);
    }
}

struct Asking {
    dialog: Arc<Dialog>,
    _counted: Counted,
}

impl Capture for Asking {
    fn stop(&self) {
        self.dialog.stopped.store(true, Ordering::SeqCst);
    }

    fn source(&self, _plan: &SourcePlan) -> Result<Box<dyn Source>, String> {
        Err("the person is still choosing".into())
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.dialog.ends.pass();
    }
}

type Build = dyn Fn(&dyn Capture, &SourcePlan) -> Result<Box<dyn Source>, String> + Send + Sync;

/// This machine with the pieces that a test needs to be otherwise. It encodes H264 Constrained
/// Baseline alone if nothing else is said, which is the H264 that the router of the test data
/// takes.
struct Scripted {
    machine: Arc<dyn System>,
    codecs: Vec<VideoCodec>,
    build: Arc<Build>,
    sources: Arc<Count>,
    sound: Box<dyn Fn() -> Box<dyn AudioSource> + Send + Sync>,
    dialog: Arc<Dialog>,
}

impl Default for Scripted {
    fn default() -> Self {
        Self {
            machine: this_machine(),
            codecs: vec![VideoCodec::H264],
            build: Arc::new(|capture, plan| capture.source(plan)),
            sources: Arc::default(),
            sound: Box::new(|| Box::new(ToneAudioSource::new(Instant::now()))),
            dialog: Arc::default(),
        }
    }
}

/// A capture whose sources are built as the test has it, and counted.
struct ScriptedCapture {
    capture: Arc<dyn Capture>,
    build: Arc<Build>,
    sources: Arc<Count>,
}

impl Capture for ScriptedCapture {
    fn stop(&self) {
        self.capture.stop();
    }

    fn source(&self, plan: &SourcePlan) -> Result<Box<dyn Source>, String> {
        let source = (self.build)(&*self.capture, plan)?;
        let counted = self.sources.one();
        Ok(Box::new(CountedSource { source, counted }))
    }
}

impl System for Scripted {
    fn codecs(&self, _choice: EncoderChoice) -> Vec<VideoCodec> {
        self.codecs.clone()
    }

    fn capture(&self, spec: &CaptureSpec, news: News) -> Result<Arc<dyn Capture>, String> {
        let capture: Arc<dyn Capture> = match spec.target {
            CaptureTarget::Pattern { .. } => self.machine.capture(spec, news)?,
            // Never the machine's own: it would ask on the real desktop.
            _ => {
                *self.dialog.news.lock().unwrap() = Some(news);
                Arc::new(Asking {
                    dialog: self.dialog.clone(),
                    _counted: self.dialog.captures.one(),
                })
            }
        };
        Ok(Arc::new(ScriptedCapture {
            capture,
            build: self.build.clone(),
            sources: self.sources.clone(),
        }))
    }

    fn sound(&self, _sound: &SoundMode) -> Box<dyn AudioSource> {
        (self.sound)()
    }
}

/// A machine whose builds wait at `gate`.
fn slow_to_build(gate: &Arc<Gate>) -> Scripted {
    let gate = gate.clone();
    Scripted {
        build: Arc::new(move |capture, plan| {
            gate.pass();
            capture.source(plan)
        }),
        ..Scripted::default()
    }
}

/// A machine whose sound waits at `gate` when an engine's thread lets go of it, so that an engine
/// with sound does not close before the gate opens.
fn slow_to_close(gate: &Arc<Gate>) -> Scripted {
    let gate = gate.clone();
    Scripted {
        sound: Box::new(move || {
            let gate = gate.clone();
            Box::new(Sound(move || gate.pass()))
        }),
        ..Scripted::default()
    }
}

// ─── The media side alone ────────────────────────────────────────

struct Live {
    media: LiveShareMedia,
    news: UnboundedReceiver<ShareInput>,
}

/// The router of the test data: Opus and H264 Constrained Baseline among its codecs.
fn router() -> Value {
    serde_json::from_str(include_str!(
        "../../../../media-engine/pylon-media/testdata/router_rtp_capabilities_opus.json"
    ))
    .unwrap()
}

/// A transport whose other end takes what comes and never answers.
fn silent_node() -> (UdpSocket, Value) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    let fingerprint = vec!["AB"; 32].join(":");
    let transport = json!({
        "id": "silent",
        "ice_parameters": {
            "usernameFragment": "ufrag", "password": "password-password", "iceLite": true
        },
        "ice_candidates": [{
            "foundation": "udpcandidate", "priority": 1, "address": "127.0.0.1", "port": port,
            "type": "host", "protocol": "udp"
        }],
        "dtls_parameters": {
            "role": "auto",
            "fingerprints": [{ "algorithm": "sha-256", "value": fingerprint }]
        },
    });
    (socket, transport)
}

fn spec(target: CaptureTarget) -> CaptureSpec {
    CaptureSpec {
        target,
        choice: EncoderChoice::Software,
        max_fps: 60,
        restore_token: None,
    }
}

/// A source of the capture 1 on the CPU.
fn source_plan() -> SourcePlan {
    SourcePlan {
        capture: CaptureId(1),
        fps: 30,
        max_width: 1280,
        max_height: 720,
        max_bitrate: 2_000_000,
        codec: VideoCodec::H264,
        choice: EncoderChoice::Software,
        degrade: Degrade::Size,
    }
}

fn is_ice(input: &ShareInput) -> bool {
    matches!(input, ShareInput::Engine(_, event) if matches!(**event, Event::IceState(_)))
}

impl Live {
    /// With its codecs known.
    fn new(scripted: Scripted) -> Self {
        let (media, news) = LiveShareMedia::with(Arc::new(scripted));
        soon("the codecs", || media.is_at_rest());
        Self { media, news }
    }

    /// The next news but for an engine's that looks for its node.
    fn next(&mut self) -> ShareInput {
        let deadline = Instant::now() + SOON;
        loop {
            match self.news.try_recv() {
                Ok(input) if is_ice(&input) => {}
                Ok(input) => return input,
                Err(_) => {
                    assert!(Instant::now() < deadline, "no news within {SOON:?}");
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// All the news there are.
    fn told(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.news.try_recv().ok())
            .map(|input| format!("{input:?}"))
            .collect()
    }

    /// A pattern's capture under the number 1.
    fn capture_pattern(&mut self) {
        let pattern = CaptureTarget::Pattern {
            width: 320,
            height: 180,
            fps: 30,
            stress: false,
        };
        self.media
            .open_capture(CaptureId(1), &spec(pattern))
            .unwrap();
        let ShareInput::Capture(CaptureId(1), CaptureNews::Ready { width, height, .. }) =
            self.next()
        else {
            panic!("the pattern is not ready");
        };
        assert_eq!((width, height), (320, 180));
    }

    /// An engine with sound toward `transport`.
    fn open_engine(&mut self, id: SenderId, transport: Value) {
        let params = OpenParams {
            router_rtp_capabilities: router(),
            transport,
            e2ee: Some(E2eeParams {
                format: 1,
                epoch: 1,
                key: [1; KEY_LEN],
                kid: 1,
                counter: 5,
                source: SourceBinding {
                    tag: STREAM_TAG,
                    stream_key: Some("k1".into()),
                },
            }),
            video: VideoParams {
                start_bitrate: 1_000_000,
                max_bitrate: 2_000_000,
                codec: VideoCodec::H264,
            },
            audio: Some(AudioParams::default()),
        };
        self.media.open_engine(id, params).unwrap();
        self.media.start_audio(id, &SoundMode::Tone).unwrap();
    }

    fn rest(&self) {
        soon("nothing is left", || self.media.is_at_rest());
    }
}

// ─── The share with it ───────────────────────────────────────────

impl WorldMedia for Live {
    fn share(&mut self) -> &mut dyn ShareMedia {
        &mut self.media
    }

    fn take_log(&mut self) -> Vec<String> {
        Vec::new()
    }

    fn take_answers(&mut self) -> Vec<ShareInput> {
        std::iter::from_fn(|| self.news.try_recv().ok()).collect()
    }

    fn left(&self) -> Option<&'static str> {
        (!self.media.is_at_rest()).then_some("a capture, a source, an engine or a thread")
    }
}

impl World<Live> {
    fn real(scripted: Scripted, software_only: bool, transport: Value) -> Self {
        let setup = ShareSetup::new(10_000, software_only, true);
        Self::with_media(setup, Live::new(scripted), router(), transport)
    }

    /// Hands over what comes until `done`.
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + SOON;
        loop {
            self.pump();
            while self.step() {}
            if done(self) {
                return;
            }
            let (log, told) = (&self.log, &self.told);
            assert!(
                Instant::now() < deadline,
                "not within {SOON:?}: {what}; {log:?}, {told:?}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The plan of the source the engine was given last.
    fn given(&self) -> Option<&SourcePlan> {
        self.share.run.as_ref()?.given.as_ref()
    }

    /// Stops the share, after which nothing of it is there.
    fn stop_to_nothing(&mut self) {
        self.stop();
        self.until("nothing is left", |world| {
            world.share.shown == ShareState::Off && world.media.media.is_at_rest()
        });
        self.assert_clean("stopped");
    }
}

fn pattern(options: ShareOptions) -> ShareRequest {
    ShareRequest {
        target: ShareTarget::Source("test:pattern:320x180@30".into()),
        options,
    }
}

fn at(fps: u32, sound: ShareSound) -> ShareOptions {
    ShareOptions {
        fps,
        sound,
        ..options()
    }
}

/// What a share at 30 a second with sound is changed to.
fn slower() -> ShareOptions {
    ShareOptions {
        optimize: Optimize::Detail,
        ..at(15, ShareSound::System)
    }
}

// ─── A share from start to stop ──────────────────────────────────

fn a_whole_share(choice: EncoderChoice) {
    let scripted = Scripted::default();
    let sources = scripted.sources.clone();
    let (_node, transport) = silent_node();
    let mut world = World::real(scripted, choice == EncoderChoice::Software, transport);

    world.start(pattern(at(30, ShareSound::System)));
    world.until(
        "a source in the engine and the sound on the node",
        |world| world.given().is_some() && world.share.has_sound(),
    );
    let given = world.given().unwrap();
    assert_eq!((given.choice, given.fps), (choice, 30));
    assert_eq!(sources.there(), 1);
    let sender = world.share.sender();

    world.with(|share, cx| share.retune(slower(), cx));
    world.until("another source in the engine", |world| {
        world.given().is_some_and(|given| given.fps == 15)
    });
    soon("the end of the source before it", || sources.ended() == [0]);
    assert_eq!(
        *sources.degrades.lock().unwrap(),
        [(0, Degrade::Size), (1, Degrade::Rate)]
    );
    assert_eq!(world.given().unwrap().choice, choice);
    assert_eq!(world.share.sender(), sender, "the engine stays");

    world.log.clear();
    for paused in [true, false] {
        world.with(|share, cx| share.pause(paused, cx));
    }
    let pauses = [
        "SetSourcePaused Stream true",
        "SetSourcePaused StreamAudio true",
        "SetSourcePaused Stream false",
        "SetSourcePaused StreamAudio false",
    ];
    assert_eq!(world.log, pauses);

    world.stop_to_nothing();
    assert_eq!(sources.there(), 0);
    let notice = |event: &&ShareEvent| matches!(event, ShareEvent::Notice(_));
    assert_eq!(world.told.iter().find(notice), None);
}

#[test]
fn a_pattern_encoded_on_the_cpu_is_put_in_an_engine_retuned_paused_and_stopped_with_nothing_left() {
    a_whole_share(EncoderChoice::Software);
}

#[test]
fn a_pattern_encoded_on_the_gpu_is_put_in_an_engine_retuned_paused_and_stopped_with_nothing_left() {
    if !video::share_codecs(EncoderChoice::Hardware).contains(&VideoCodec::H264) {
        eprintln!("skipped: this machine's GPU encodes no H264");
        return;
    }
    a_whole_share(EncoderChoice::Hardware);
}

#[test]
fn an_encoder_that_does_not_open_gives_way_to_the_one_on_the_cpu() {
    let scripted = Scripted {
        build: Arc::new(|capture, plan| match plan.choice {
            EncoderChoice::Hardware => Err("no device".into()),
            EncoderChoice::Software => capture.source(plan),
        }),
        ..Scripted::default()
    };
    let (_node, transport) = silent_node();
    let mut world = World::real(scripted, false, transport);
    world.start(pattern(at(30, ShareSound::Off)));
    world.until("a source in the engine", |world| world.given().is_some());
    assert_eq!(world.given().unwrap().choice, EncoderChoice::Software);
    world.stop_to_nothing();
}

// ─── Let go of while it is made ──────────────────────────────────

#[test]
fn a_source_let_go_of_while_it_is_built_ends_once_it_is_and_is_not_told_of() {
    let gate = Arc::new(Gate::default());
    let scripted = slow_to_build(&gate);
    let sources = scripted.sources.clone();
    let mut live = Live::new(scripted);
    live.capture_pattern();
    live.media.build_source(SourceId(2), &source_plan());
    gate.reached();
    live.media.drop_source(SourceId(2));
    // Its capture may go before it is built too.
    live.media.drop_capture(CaptureId(1));
    gate.open();
    live.rest();
    assert_eq!(sources.ended(), [0], "it was built, and ended");
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn a_built_source_no_engine_runs_ends_on_another_thread_than_the_callers() {
    let scripted = Scripted::default();
    let sources = scripted.sources.clone();
    let mut live = Live::new(scripted);
    live.capture_pattern();
    for id in [2, 3] {
        live.media.build_source(SourceId(id), &source_plan());
        let news = live.next();
        assert!(matches!(news, ShareInput::Source(SourceId(built), Ok(())) if built == id));
    }
    live.media.drop_source(SourceId(2));
    // An order that cannot be carried out lets go of the source it was given.
    let refused = live.media.start(SenderId(9), SourceId(3));
    assert_eq!(refused, Err("there is no such engine".into()));
    live.media.drop_capture(CaptureId(1));
    live.rest();
    let ended = sources.ended.lock().unwrap().clone();
    assert_eq!(ended.len(), 2);
    let here = thread::current().id();
    assert!(ended.iter().all(|(_, thread)| *thread != here));
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn a_capture_let_go_of_while_the_person_chooses_is_told_to_stop_and_not_waited_for() {
    let scripted = Scripted::default();
    let dialog = scripted.dialog.clone();
    let mut live = Live::new(scripted);
    let desktop = spec(CaptureTarget::Desktop);
    live.media.open_capture(CaptureId(1), &desktop).unwrap();
    live.media.drop_capture(CaptureId(1));
    // It cannot have waited: the capture's end is held up until the gate opens.
    assert!(dialog.stopped.load(Ordering::SeqCst));
    dialog.ends.reached();
    assert!(!live.media.is_at_rest());
    // The person had chosen just before the dialog went.
    dialog.say(CaptureNews::Ready {
        width: 640,
        height: 360,
        restore_token: Some("t".into()),
    });
    dialog.ends.open();
    live.rest();
    assert_eq!(dialog.captures.there(), 0);
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn a_closing_engine_is_not_waited_for_and_tells_nothing_more_but_that_it_closed() {
    let gate = Arc::new(Gate::default());
    let mut live = Live::new(slow_to_close(&gate));
    let (_node, transport) = silent_node();
    let id = SenderId(4);
    live.open_engine(id, transport);
    live.media.set_preview_tap(id, None).unwrap();
    live.media.close_engine(id);
    live.told();
    gate.reached();
    assert!(!live.media.is_at_rest());
    assert_eq!(live.told(), NOTHING, "it has not closed yet");
    for refused in [
        live.media.set_paused(id, true),
        live.media.set_preview_tap(id, None),
    ] {
        assert_eq!(refused, Err("there is no such engine".into()));
    }
    gate.open();
    live.rest();
    assert_eq!(live.told(), ["EngineClosed(SenderId(4))"]);
}

#[test]
fn a_media_side_let_go_of_ends_what_it_was_making_without_waiting() {
    let gate = Arc::new(Gate::default());
    let scripted = Scripted {
        build: slow_to_build(&gate).build,
        ..slow_to_close(&gate)
    };
    let (sources, dialog) = (scripted.sources.clone(), scripted.dialog.clone());
    let mut live = Live::new(scripted);
    let (_node, transport) = silent_node();
    live.capture_pattern();
    let desktop = spec(CaptureTarget::Desktop);
    live.media.open_capture(CaptureId(2), &desktop).unwrap();
    live.media.build_source(SourceId(3), &source_plan());
    gate.reached();
    live.open_engine(SenderId(4), transport);

    let Live { media, mut news } = live;
    drop(media);
    assert!(dialog.stopped.load(Ordering::SeqCst));
    assert!(sources.ended().is_empty(), "it is still being built");
    gate.open();
    dialog.ends.open();
    // The channel ends with the last thread that could tell something.
    let deadline = Instant::now() + SOON;
    loop {
        assert!(Instant::now() < deadline, "something is left");
        match news.try_recv() {
            Ok(input) => assert!(!matches!(input, ShareInput::Source(..)), "{input:?}"),
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(1)),
        }
    }
    soon("the end of the source and of the captures", || {
        sources.ended() == [0] && dialog.captures.there() == 0
    });
}

// ─── A close that never returns ──────────────────────────────────

#[test]
fn a_share_whose_engine_never_closes_is_off_with_its_key_id_back_after_the_limit() {
    let gate = Arc::new(Gate::default());
    let (_node, transport) = silent_node();
    let mut world = World::real(slow_to_close(&gate), true, transport);
    world.start(pattern(at(30, ShareSound::System)));
    world.until(
        "a source in the engine and the sound on the node",
        |world| world.given().is_some() && world.share.has_sound(),
    );
    world.stop();
    gate.reached();
    world.until("the node and the backend have it back", |world| {
        world.server.transports.is_empty() && world.server.streams.is_empty()
    });
    assert!(world.share.is_closing());
    assert_eq!(world.keys.held.len(), 1);
    assert_eq!(world.next_deadline(), CLOSE_LIMIT);
    assert!(!world.share.is_closing());
    assert!(world.keys.held.is_empty());
    assert_eq!(world.share.shown, ShareState::Off);
    assert!(!world.media.media.is_at_rest(), "it is left behind");

    // Should it close after all, that is no news to the share.
    gate.open();
    world.until("nothing is left", |world| world.media.media.is_at_rest());
    world.until("it was told of", |world| world.inbox.is_empty());
    world.assert_clean("closed late");
}

/// Set for the process that is to exit with an engine that never closes.
const EXITING: &str = "PYLON_TEST_EXIT_WITH_A_STUCK_ENGINE";

#[test]
fn a_process_with_an_engine_that_never_closes_exits() {
    if std::env::var_os(EXITING).is_some() {
        let gate = Arc::new(Gate::default());
        let mut live = Live::new(slow_to_close(&gate));
        let (_node, transport) = silent_node();
        live.open_engine(SenderId(1), transport);
        // Within a runtime, as in a call: a runtime waits for its own threads when it ends.
        let runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = { runtime }.build().unwrap();
        runtime.block_on(async { drop(live) });
        drop(runtime);
        gate.reached();
        return;
    }
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::a_process_with_an_engine_that_never_closes_exits");
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args([&test, "--exact"])
        .env(EXITING, "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + SOON;
    while process.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            process.kill().unwrap();
            process.wait().unwrap();
            panic!("the process did not exit within {SOON:?}");
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = process.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("1 passed"), "it ran nothing: {said}");
}

// ─── What engines tell ───────────────────────────────────────────

#[test]
fn an_engines_events_are_handed_on_in_order_and_an_end_without_its_closed_is_a_loss() {
    let begins = [Event::IceState(IceState::Checking), Event::Connected];
    for (last, told) in [
        (Some(CloseReason::Disconnected), "Closed(Disconnected)"),
        (None, "EngineLost(SenderId(4))"),
    ] {
        let (events, received) = mpsc::channel();
        for event in begins.iter().cloned().chain(last.map(Event::Closed)) {
            events.send(event).unwrap();
        }
        drop(events);
        let (out, mut news) = unbounded_channel();
        hand_on(SenderId(4), received, &Line::new(&out));
        let news: Vec<String> = std::iter::from_fn(|| news.try_recv().ok())
            .map(|input| format!("{input:?}"))
            .collect();
        let wanted = ["IceState(Checking)", "Connected", told];
        assert_eq!(news.len(), wanted.len(), "{news:?}");
        for (news, wanted) in news.iter().zip(wanted) {
            assert!(news.contains(wanted), "{news} is not {wanted}");
        }
    }
}

#[test]
fn an_engine_that_panics_is_told_of_as_lost_and_can_still_be_closed() {
    let scripted = Scripted {
        sound: Box::new(|| Box::new(Sound(|| panic!("on the engine's thread, on purpose")))),
        ..Scripted::default()
    };
    let mut live = Live::new(scripted);
    let (_node, transport) = silent_node();
    let id = SenderId(4);
    live.open_engine(id, transport);
    // The engine's thread lets go of the sound.
    live.media.end_audio(id).unwrap();
    assert!(matches!(live.next(), ShareInput::EngineLost(lost) if lost == id));
    assert!(live.media.set_paused(id, true).is_err());
    live.media.close_engine(id);
    live.rest();
    assert_eq!(live.told(), ["EngineClosed(SenderId(4))"]);
}

// ─── What it answers by itself ───────────────────────────────────

/// A machine whose GPU's driver answers once the gate is open.
struct SlowDriver(Arc<Gate>);

impl System for SlowDriver {
    fn codecs(&self, choice: EncoderChoice) -> Vec<VideoCodec> {
        if choice == EncoderChoice::Hardware {
            self.0.pass();
        }
        vec![VideoCodec::Av1]
    }

    fn capture(&self, _spec: &CaptureSpec, _news: News) -> Result<Arc<dyn Capture>, String> {
        Err("this machine captures nothing".into())
    }

    fn sound(&self, _sound: &SoundMode) -> Box<dyn AudioSource> {
        Box::new(Sound(|| {}))
    }
}

#[test]
fn until_the_driver_has_answered_the_gpu_encodes_nothing_and_asking_does_not_wait() {
    let gate = Arc::new(Gate::default());
    let (mut media, _news) = LiveShareMedia::with(Arc::new(SlowDriver(gate.clone())));
    gate.reached();
    assert_eq!(media.codecs(EncoderChoice::Hardware), []);
    assert_eq!(media.codecs(EncoderChoice::Software), [VideoCodec::Av1]);
    gate.open();
    soon("the driver's answer", || {
        media.codecs(EncoderChoice::Hardware) == [VideoCodec::Av1]
    });

    let refused = media.open_capture(CaptureId(1), &spec(CaptureTarget::Desktop));
    assert_eq!(refused, Err("this machine captures nothing".into()));
    soon("nothing is left", || media.is_at_rest());
}

#[test]
fn this_machines_encoders_are_known_once_its_driver_has_answered() {
    let (media, _news) = LiveShareMedia::new();
    soon("the codecs", || media.is_at_rest());
    for choice in [EncoderChoice::Hardware, EncoderChoice::Software] {
        assert_eq!(media.codecs(choice), video::share_codecs(choice));
    }
}

#[test]
fn a_build_that_fails_panics_or_has_no_capture_is_told_with_its_reason() {
    let scripted = Scripted {
        build: Arc::new(|_, plan| match plan.fps {
            30 => Err("no device".into()),
            _ => panic!("in an encoder, on purpose"),
        }),
        ..Scripted::default()
    };
    let mut live = Live::new(scripted);
    live.capture_pattern();
    let panics = SourcePlan {
        fps: 60,
        ..source_plan()
    };
    let nothing = SourcePlan {
        capture: CaptureId(8),
        ..source_plan()
    };
    for (id, plan, reason) in [
        (2, source_plan(), "no device"),
        (3, panics, "building the source panicked"),
        (4, nothing, "what was to be shared is not captured any more"),
    ] {
        live.media.build_source(SourceId(id), &plan);
        let ShareInput::Source(SourceId(built), Err(told)) = live.next() else {
            panic!("no answer to {id}");
        };
        assert_eq!((built, told.as_str()), (id, reason));
    }
    live.media.drop_capture(CaptureId(1));
    live.rest();
}
