// The camera's state machine with its real media side, against the scripted server of this module's
// parent and a stand-in for the node on loopback: drawn cameras, real encoders and real engines,
// without a device and without a node.
//
// Whatever has to be late or stuck here waits at a `Gate` that the test opens, not for a time.

use std::{
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use pylon_media::{
    Error,
    stand_in::{Seen, StandInNode},
    video::{
        Produced,
        camera::{self as cameras, CameraInfo, I420Frame, open_synthetic},
    },
};
use tokio::sync::mpsc::{UnboundedReceiver, error::TryRecvError, unbounded_channel};

use super::*;
use crate::camera::live::{Line, LiveCameraMedia, News as Tell, System, hand_on};

/// The longest a test waits for something that should come at once.
const SOON: Duration = Duration::from_secs(10);

// ─── What a test puts in the place of the machine's cameras ──────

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

/// Which devices were opened and closed, in that order.
#[derive(Clone, Default)]
struct Devices(Arc<Mutex<Vec<String>>>);

impl Devices {
    fn log(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn say(&self, line: String) {
        self.0.lock().unwrap().push(line);
    }

    fn until(&self, what: &[&str]) {
        soon(&format!("{what:?}"), || self.log() == what);
    }
}

type Closes = Arc<dyn Fn(&str) + Send + Sync>;

/// A drawn camera as a device that is seen to open and to close.
struct Drawn {
    camera: Box<dyn cameras::Camera>,
    name: String,
    devices: Devices,
    closes: Closes,
    /// Where a read that gets no picture any more waits, once `stuck`.
    hangs: Arc<Gate>,
    stuck: Arc<AtomicBool>,
}

impl cameras::Camera for Drawn {
    fn next(&mut self, until: Instant) -> Result<Produced<I420Frame>, Error> {
        if self.stuck.load(Ordering::SeqCst) {
            self.hangs.pass();
        }
        self.camera.next(until)
    }
}

impl Drop for Drawn {
    fn drop(&mut self) {
        (self.closes)(&self.name);
        self.devices.say(format!("close {}", self.name));
    }
}

type Opens = Box<dyn Fn(&str, &Tell) -> Result<(), String> + Send + Sync>;

/// Cameras that are all drawn. The one of the tests is called "drawn".
struct Scripted {
    lists: Box<dyn Fn() -> Result<Vec<&'static str>, String> + Send + Sync>,
    /// Runs in the open of a device, before it is there.
    opens: Opens,
    /// Runs in the close of one.
    closes: Closes,
    devices: Devices,
    hangs: Arc<Gate>,
    stuck: Arc<AtomicBool>,
}

impl Default for Scripted {
    fn default() -> Self {
        Self {
            lists: Box::new(|| Ok(vec!["a", "b"])),
            opens: Box::new(|_, _| Ok(())),
            closes: Arc::new(|_| {}),
            devices: Devices::default(),
            hangs: Arc::default(),
            stuck: Arc::default(),
        }
    }
}

impl System for Scripted {
    fn list(&self) -> Result<Vec<CameraInfo>, String> {
        let info = |id: &str| CameraInfo {
            id: id.into(),
            name: format!("the camera {id}"),
        };
        Ok((self.lists)()?.into_iter().map(info).collect())
    }

    fn open(&self, id: Option<&str>, news: Tell) -> Result<Box<dyn cameras::Camera>, String> {
        let name = id.unwrap_or("drawn").to_owned();
        self.devices.say(format!("open {name}"));
        (self.opens)(&name, &news)?;
        let camera = open_synthetic(news).map_err(|error| error.to_string())?;
        Ok(Box::new(Drawn {
            camera,
            name,
            devices: self.devices.clone(),
            closes: self.closes.clone(),
            hangs: self.hangs.clone(),
            stuck: self.stuck.clone(),
        }))
    }
}

fn named(id: &str) -> CameraDevice {
    CameraDevice::Named(id.into())
}

// ─── The media side alone ────────────────────────────────────────

struct Live {
    media: LiveCameraMedia,
    news: UnboundedReceiver<CameraInput>,
}

/// The router of the test data, with H264 Constrained Baseline among its codecs.
fn router() -> Value {
    serde_json::from_str(include_str!(
        "../../../../media-engine/pylon-media/testdata/router_rtp_capabilities_opus.json"
    ))
    .unwrap()
}

fn is_ice(input: &CameraInput) -> bool {
    matches!(input, CameraInput::Engine(_, event) if matches!(**event, Event::IceState(_)))
}

impl Live {
    fn new(scripted: Scripted) -> Self {
        let (media, news) = LiveCameraMedia::with(Arc::new(scripted));
        Self { media, news }
    }

    /// The next news but for an engine's that looks for its node.
    fn next(&mut self) -> CameraInput {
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

    /// The next news, which is of the device `id`.
    fn device_news(&mut self, id: u64) -> DeviceNews {
        match self.next() {
            CameraInput::Device(CameraId(of), news) if of == id => news,
            other => panic!("not of the device {id}: {other:?}"),
        }
    }

    /// All the news there are.
    fn told(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.news.try_recv().ok())
            .map(|input| format!("{input:?}"))
            .collect()
    }

    fn open(&mut self, id: u64, device: &CameraDevice) {
        self.media.open_camera(CameraId(id), device).unwrap();
    }

    fn close(&mut self, id: u64) {
        self.media.close_camera(CameraId(id));
    }

    /// An engine toward `node`, connected.
    fn open_engine(&mut self, id: SenderId, node: &mut StandInNode) {
        let params = OpenParams {
            router_rtp_capabilities: router(),
            transport: node.transport().clone(),
            e2ee: Some(E2eeParams {
                format: 1,
                epoch: 1,
                key: [1; KEY_LEN],
                kid: 1,
                counter: 5,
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
        let opened = self.media.open_engine(id, params).unwrap();
        node.connect(&opened.dtls_parameters);
    }

    fn rest(&self) {
        soon("nothing is left", || self.media.is_at_rest());
    }
}

const READY: DeviceNews = DeviceNews::Ready {
    width: 1280,
    height: 720,
};

// ─── The camera with it ──────────────────────────────────────────

impl WorldMedia for Live {
    fn camera(&mut self) -> &mut dyn CameraMedia {
        &mut self.media
    }

    fn take_log(&mut self) -> Vec<String> {
        Vec::new()
    }

    fn take_answers(&mut self) -> Vec<CameraInput> {
        std::iter::from_fn(|| self.news.try_recv().ok()).collect()
    }

    fn left(&self) -> Option<&'static str> {
        (!self.media.is_at_rest()).then_some("a camera, an engine or a thread")
    }
}

/// A camera toward a stand-in for the node, which connects when the server is asked to.
struct Call {
    world: World<Live>,
    node: Arc<Mutex<StandInNode>>,
}

/// The node of `world`'s next transport.
fn node_of(world: &mut World<Live>) -> Arc<Mutex<StandInNode>> {
    let node = StandInNode::new(&router());
    world.server.transport = node.transport().clone();
    let node = Arc::new(Mutex::new(node));
    let connected = node.clone();
    world.server.connects = Some(Box::new(move |dtls| {
        connected.lock().unwrap().connect(dtls);
    }));
    node
}

impl Call {
    /// With the drawn camera chosen.
    fn new(scripted: Scripted) -> Self {
        Self::with_device(Some(SYNTHETIC.into()), true, scripted)
    }

    fn with_device(device: Option<String>, test_sources: bool, scripted: Scripted) -> Self {
        let camera = Camera::new(device, test_sources);
        let mut world = World::with_media(camera, Live::new(scripted), router(), Value::Null);
        let node = node_of(&mut world);
        Self { world, node }
    }

    /// A camera whose pictures arrive.
    fn live(scripted: Scripted) -> Self {
        let mut call = Self::new(scripted);
        call.world.start();
        call.until_live();
        call
    }

    fn live_with(device: Option<&str>, scripted: Scripted) -> Self {
        let mut call = Self::with_device(device.map(String::from), false, scripted);
        call.world.start();
        call.until_live();
        call
    }

    /// Hands over what comes until `done`.
    fn until(&mut self, what: &str, done: impl Fn(&World<Live>) -> bool) {
        let deadline = Instant::now() + SOON;
        loop {
            self.world.pump();
            while self.world.step() {}
            if done(&self.world) {
                return;
            }
            let (log, told) = (&self.world.log, &self.world.told);
            assert!(
                Instant::now() < deadline,
                "not within {SOON:?}: {what}; {log:?}, {told:?}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn until_live(&mut self) {
        self.until("it is live", World::is_live);
    }

    fn seen(&self) -> Seen {
        self.node.lock().unwrap().seen()
    }

    /// The SSRCs of the small layer and of the large one.
    fn layers(&self) -> [u32; 2] {
        let run = self.world.camera.run.as_ref().unwrap();
        let encodings = &run.sender.as_ref().unwrap().rtp_parameters["encodings"];
        [0, 1].map(|n| encodings[n]["ssrc"].as_u64().unwrap() as u32)
    }

    fn arrived(&self, ssrc: u32) -> usize {
        self.seen().ends(ssrc)
    }

    /// Until `more` pictures of each of `ssrcs` have come beside those that had.
    fn until_more(&mut self, ssrcs: &[u32], more: usize) {
        let before = self.seen();
        let node = self.node.clone();
        self.until("more pictures", |_| {
            let seen = node.lock().unwrap().seen();
            let came = |ssrc: &u32| seen.ends(*ssrc) >= before.ends(*ssrc) + more;
            ssrcs.iter().all(came)
        });
    }

    /// Until the engine says that it encodes pictures of `size`.
    fn until_size(&mut self, size: (u32, u32)) {
        self.until("pictures of that size", |world| {
            let stats = world.camera.stats();
            stats.is_some_and(|stats| {
                (stats.encoded_width, stats.encoded_height) == (Some(size.0), Some(size.1))
            })
        });
    }

    /// Every picture of `ssrc` that came: whole, in sequence without a gap, sealed under the kid 1,
    /// the first a key frame. How many under each of the epochs 1 and 2.
    fn check_pictures(&self, ssrc: u32) -> [usize; 2] {
        let seen = self.seen();
        assert!(seen.unbroken(ssrc), "a sequence number is missing");
        let mut epochs = [0, 0];
        for (n, frame) in seen.frames(ssrc).iter().enumerate() {
            assert!(n > 0 || is_key_frame(&frame.data), "no key frame");
            // A sealed frame ends in its kid, its epoch, the size of all that and a mark.
            let [.., kid, epoch, _, 0xfa, 0xfa] = frame.data[..] else {
                panic!("a picture in the clear");
            };
            assert_eq!(kid, 1);
            epochs[usize::from(epoch) - 1] += 1;
        }
        epochs
    }

    /// Nothing arrives for a while but what was on its way.
    fn assert_silent(&self, ssrc: u32) {
        thread::sleep(Duration::from_millis(300));
        let before = self.arrived(ssrc);
        thread::sleep(Duration::from_millis(400));
        assert_eq!(self.arrived(ssrc), before);
    }

    /// Stops the camera, after which nothing of it is there.
    fn stop_to_nothing(&mut self) {
        self.world.stop();
        self.until("nothing is left", |world| {
            world.camera.shown == ShareState::Off && world.media.media.is_at_rest()
        });
        self.world.assert_clean("stopped");
    }
}

/// Whether a sealed picture comes with its parameter sets, which are not encrypted.
fn is_key_frame(data: &[u8]) -> bool {
    let sps = |w: &[u8]| w[..4] == [0, 0, 0, 1] && w[4] & 31 == 7;
    data.windows(5).any(sps)
}

fn key_frames(seen: &Seen, ssrc: u32) -> usize {
    let frames = seen.frames(ssrc);
    let keys = frames.iter().filter(|frame| is_key_frame(&frame.data));
    keys.count()
}

/// What the two layers may send. The start's is the least the large one is sent at.
const BOTH: LayerCaps = LayerCaps {
    small_bps: CAMERA_SMALL_BPS,
    large_bps: Some(CAMERA_LARGE_MIN_BPS),
    seek_bps: 0,
};

#[test]
fn a_drawn_camera_is_sent_in_two_layers_shed_paused_changed_and_stopped_with_nothing_left() {
    let scripted = Scripted::default();
    let devices = scripted.devices.clone();
    let mut call = Call::live(scripted);
    assert_eq!(call.world.camera.shown, state_of(live(false, HD)));
    let ssrcs = call.layers();
    let [small, large] = ssrcs;
    call.until_more(&ssrcs, 5);
    for ssrc in ssrcs {
        assert!(call.check_pictures(ssrc)[0] > 5);
    }
    assert_eq!(call.world.camera.stats().unwrap().layers, Some(2));

    // The large layer goes and comes back.
    let shed = LayerCaps {
        large_bps: None,
        ..BOTH
    };
    call.world.with(|camera, cx| camera.set_caps(shed, cx));
    call.until_size((320, 180));
    call.assert_silent(large);
    call.until_more(&[small], 5);
    call.world.with(|camera, cx| camera.set_caps(BOTH, cx));
    call.until_size(HD);
    call.until_more(&ssrcs, 5);

    // Without a key nothing is sent, though the device stays open. It goes on under another key.
    call.world.with(|camera, cx| camera.sending_key(None, cx));
    call.assert_silent(small);
    call.world.keys.epoch = Some(2);
    call.world
        .with(|camera, cx| camera.sending_key(Some(key(2)), cx));
    call.until_more(&ssrcs, 5);
    let before = ssrcs.map(|ssrc| key_frames(&call.seen(), ssrc));
    call.world.with(|camera, cx| camera.send_key_frame(cx));
    let node = call.node.clone();
    call.until("a key frame of both", |_| {
        let seen = node.lock().unwrap().seen();
        (0..2).all(|n| key_frames(&seen, ssrcs[n]) > before[n])
    });
    for ssrc in ssrcs {
        assert!(call.check_pictures(ssrc)[1] > 0, "sealed with the next key");
    }

    // The pause closes the device.
    assert_eq!(devices.log(), ["open drawn"]);
    call.world.pause(true);
    devices.until(&["open drawn", "close drawn"]);
    call.assert_silent(small);
    call.assert_silent(large);
    assert_eq!(call.world.camera.shown, state_of(live(true, HD)));
    call.world.pause(false);
    call.until_more(&ssrcs, 5);
    assert_eq!(devices.log(), ["open drawn", "close drawn", "open drawn"]);

    // The other device is open before this one closes.
    call.world.device("b");
    call.until("the other device in the engine", |world| {
        let run = world.camera.run.as_ref().unwrap();
        run.next.is_none() && run.device.as_ref().unwrap().device == named("b")
    });
    let changed = [
        "open drawn",
        "close drawn",
        "open drawn",
        "open b",
        "close drawn",
    ];
    devices.until(&changed);
    call.until_more(&ssrcs, 5);
    assert_eq!(call.layers(), ssrcs, "the stream stays");
    for ssrc in ssrcs {
        call.check_pictures(ssrc);
    }

    call.stop_to_nothing();
    assert_eq!(devices.log().last().unwrap(), "close b");
    let notice = |event: &&CameraEvent| matches!(event, CameraEvent::Notice(_));
    assert_eq!(call.world.told.iter().find(notice), None);
}

fn state_of(event: CameraEvent) -> ShareState {
    match event {
        CameraEvent::State(state) => state,
        CameraEvent::Notice(notice) => panic!("no state: {notice:?}"),
    }
}

#[test]
fn a_node_that_refuses_two_layers_gets_the_large_one_alone() {
    let mut call = Call::new(Scripted::default());
    call.world.server.refuses = [("CreateSource", ErrorCode::InvalidArgument)].into();
    call.world.start();
    call.until_live();
    let run = call.world.camera.run.as_ref().unwrap();
    let rtp = &run.sender.as_ref().unwrap().rtp_parameters;
    assert_eq!(rtp["encodings"].as_array().unwrap().len(), 1);
    let large = rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32;
    call.until_more(&[large], 5);
    assert_eq!(call.seen().ssrcs(), [large]);
    call.until_size(HD);
    call.stop_to_nothing();
}

#[test]
fn a_camera_stays_open_over_a_new_session_whose_engine_sends_its_pictures() {
    let scripted = Scripted::default();
    let devices = scripted.devices.clone();
    let mut call = Call::live(scripted);
    let before = call.world.camera.sender();
    call.world.lose_session();
    call.node = node_of(&mut call.world);
    call.world.enter_session();
    call.until("live again", |world| {
        world.is_live() && world.camera.sender() != before
    });
    let ssrcs = call.layers();
    call.until_more(&ssrcs, 5);
    assert_eq!(devices.log(), ["open drawn"]);
    call.stop_to_nothing();
    assert_eq!(devices.log(), ["open drawn", "close drawn"]);
}

#[test]
fn changing_between_default_and_its_named_device_keeps_the_open_camera() {
    let scripted = Scripted::default();
    let devices = scripted.devices.clone();
    let mut call = Call::live_with(None, scripted);
    let ssrcs = call.layers();
    let first_id = call
        .world
        .camera
        .run
        .as_ref()
        .unwrap()
        .device
        .as_ref()
        .unwrap()
        .id;
    assert_eq!(devices.log(), ["open a"]);

    // Default resolves to "a": naming "a" keeps the open handle without reopening or closing it.
    call.world.device("a");
    call.until("same device kept as named", |world| {
        let run = world.camera.run.as_ref().unwrap();
        run.next.is_none() && run.device.as_ref().unwrap().device == named("a")
    });
    assert_eq!(devices.log(), ["open a"]);
    let run = call.world.camera.run.as_ref().unwrap();
    assert_eq!(run.device.as_ref().unwrap().id, first_id);
    assert_eq!(run.given, Some(first_id));
    call.until_more(&ssrcs, 5);

    // Switching back to Default, which still resolves to "a", also keeps the open handle.
    call.world.with(|camera, cx| camera.set_device(None, cx));
    call.until("same device kept as default", |world| {
        let run = world.camera.run.as_ref().unwrap();
        run.next.is_none() && run.device.as_ref().unwrap().device == CameraDevice::Default
    });
    assert_eq!(devices.log(), ["open a"]);
    let run = call.world.camera.run.as_ref().unwrap();
    assert_eq!(run.device.as_ref().unwrap().id, first_id);
    assert_eq!(run.given, Some(first_id));
    call.until_more(&ssrcs, 5);

    let notice = |event: &&CameraEvent| matches!(event, CameraEvent::Notice(_));
    assert_eq!(call.world.told.iter().find(notice), None);

    call.stop_to_nothing();
    assert_eq!(devices.log(), ["open a", "close a"]);
}

#[test]
fn changing_from_a_named_camera_to_default_switches_when_default_is_another_device() {
    let scripted = Scripted::default();
    let devices = scripted.devices.clone();
    let mut call = Call::live_with(Some("b"), scripted);
    let ssrcs = call.layers();
    let first_id = call
        .world
        .camera
        .run
        .as_ref()
        .unwrap()
        .device
        .as_ref()
        .unwrap()
        .id;
    assert_eq!(devices.log(), ["open b"]);

    // Default resolves to "a", which differs from the open "b": it opens "a" and closes "b".
    call.world.with(|camera, cx| camera.set_device(None, cx));
    call.until("switched to default device", |world| {
        let run = world.camera.run.as_ref().unwrap();
        run.next.is_none() && run.device.as_ref().unwrap().device == CameraDevice::Default
    });
    devices.until(&["open b", "open a", "close b"]);
    let run = call.world.camera.run.as_ref().unwrap();
    assert_ne!(run.device.as_ref().unwrap().id, first_id);
    call.until_more(&ssrcs, 5);
    let notice = |event: &&CameraEvent| matches!(event, CameraEvent::Notice(_));
    assert_eq!(call.world.told.iter().find(notice), None);

    call.stop_to_nothing();
    assert_eq!(devices.log(), ["open b", "open a", "close b", "close a"]);
}

// ─── Which device, and what it tells ─────────────────────────────

#[test]
fn the_camera_of_no_setting_is_the_first_of_the_list() {
    let scripted = Scripted::default();
    let devices = scripted.devices.clone();
    let mut live = Live::new(scripted);
    live.open(1, &CameraDevice::Default);
    assert_eq!(live.device_news(1), READY);
    live.close(1);
    live.rest();
    assert_eq!(devices.log(), ["open a", "close a"]);
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn opening_a_device_that_is_already_open_or_opening_tells_same_as_without_reopening() {
    let scripted = Scripted::default();
    let devices = scripted.devices.clone();
    let mut live = Live::new(scripted);
    live.open(1, &CameraDevice::Default);
    assert_eq!(live.device_news(1), READY);
    live.open(2, &named("a"));
    assert_eq!(live.device_news(2), DeviceNews::SameAs(CameraId(1)));
    live.close(2);
    live.open(3, &CameraDevice::Default);
    assert_eq!(live.device_news(3), DeviceNews::SameAs(CameraId(1)));
    live.close(3);
    assert_eq!(devices.log(), ["open a"]);
    live.close(1);
    live.rest();
    assert_eq!(devices.log(), ["open a", "close a"]);
    assert_eq!(live.told(), NOTHING);

    // Same while the first handle is still inside `system.open`.
    let gate = Arc::new(Gate::default());
    let opens = gate.clone();
    let scripted = Scripted {
        opens: Box::new(move |_, _| {
            opens.pass();
            Ok(())
        }),
        ..Scripted::default()
    };
    let devices = scripted.devices.clone();
    let mut live = Live::new(scripted);
    live.open(1, &named("a"));
    gate.reached();
    live.open(2, &CameraDevice::Default);
    assert_eq!(live.device_news(2), DeviceNews::SameAs(CameraId(1)));
    live.close(2);
    gate.open();
    assert_eq!(live.device_news(1), READY);
    live.close(1);
    live.rest();
    assert_eq!(devices.log(), ["open a", "close a"]);
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn a_camera_that_does_not_open_is_told_of_with_the_reason() {
    type Lists = fn() -> Result<Vec<&'static str>, String>;
    type Fails = fn(&str, &Tell) -> Result<(), String>;
    let (lists, opens): (Lists, Fails) = (|| Ok(vec!["a"]), |_, _| Ok(()));
    let cases: [(Lists, Fails, &str); 5] = [
        (|| Ok(vec![]), opens, "No Camera Detected."),
        (|| Err("no service".into()), opens, "no service"),
        (lists, |_, _| Err("in use".into()), "in use"),
        (
            lists,
            |_, _| panic!("in the driver, on purpose"),
            "opening the camera panicked",
        ),
        // One that says itself why is not told of twice.
        (
            lists,
            |_, tell| {
                tell(cameras::CameraEvent::Ended("unplugged".into()));
                Err("no device".into())
            },
            "unplugged",
        ),
    ];
    for (lists, opens, reason) in cases {
        let mut live = Live::new(Scripted {
            lists: Box::new(lists),
            opens: Box::new(opens),
            ..Scripted::default()
        });
        live.open(1, &CameraDevice::Default);
        assert_eq!(live.device_news(1), DeviceNews::Ended(reason.into()));
        live.close(1);
        live.rest();
        assert_eq!(live.told(), NOTHING);
    }
}

#[test]
fn a_camera_that_says_it_is_ready_before_it_is_there_is_told_of_once_it_is() {
    let gate = Arc::new(Gate::default());
    let opens = gate.clone();
    let mut live = Live::new(Scripted {
        opens: Box::new(move |_, tell| {
            tell(cameras::CameraEvent::Ready {
                width: 640,
                height: 480,
                fps: 15,
                format: "early",
            });
            opens.pass();
            Ok(())
        }),
        ..Scripted::default()
    });
    live.open(1, &named("a"));
    gate.reached();
    assert_eq!(live.told(), NOTHING, "no source could be made over it");
    gate.open();
    // The drawn camera of the test says its own size while it opens, after that.
    assert_eq!(live.device_news(1), READY);
    live.close(1);
    live.rest();
}

#[test]
fn a_source_over_a_camera_that_is_not_open_is_told_of_as_one_that_failed() {
    let mut live = Live::new(Scripted::default());
    let mut node = StandInNode::new(&router());
    let id = SenderId(4);
    live.open_engine(id, &mut node);
    assert_eq!(
        live.media.start(SenderId(5), CameraId(1)),
        Err("there is no such engine".into())
    );
    live.media.start(id, CameraId(1)).unwrap();
    let failure = loop {
        if let CameraInput::Engine(_, event) = live.next()
            && let Event::Call(CallNews::SourceFailed { message }) = *event
        {
            break message;
        }
    };
    assert_eq!(failure, "the camera is not open");
    // Another takes its place.
    live.open(1, &named("a"));
    while !matches!(live.next(), CameraInput::Device(CameraId(1), READY)) {}
    live.media.replace_source(id, CameraId(1)).unwrap();
    soon("pictures", || node.seen().ssrcs().len() == 2);
    live.media.close_engine(id);
    live.close(1);
    live.rest();
}

// ─── Let go of while it is made ──────────────────────────────────

#[test]
fn a_camera_let_go_of_while_it_opens_is_closed_once_it_is_open_and_not_told_of() {
    let gate = Arc::new(Gate::default());
    let opens = gate.clone();
    let scripted = Scripted {
        opens: Box::new(move |_, _| {
            opens.pass();
            Ok(())
        }),
        ..Scripted::default()
    };
    let devices = scripted.devices.clone();
    let mut live = Live::new(scripted);
    live.open(1, &named("a"));
    gate.reached();
    live.close(1);
    // The next camera on the same device, given time to come in between.
    live.open(2, &named("a"));
    thread::sleep(Duration::from_millis(20));
    gate.open();
    assert_eq!(live.device_news(2), READY);
    live.close(2);
    live.rest();
    assert_eq!(devices.log(), ["open a", "close a", "open a", "close a"]);
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn a_camera_let_go_of_while_the_cameras_are_listed_is_never_opened() {
    let gate = Arc::new(Gate::default());
    let lists = gate.clone();
    let scripted = Scripted {
        lists: Box::new(move || {
            lists.pass();
            Ok(vec!["a"])
        }),
        ..Scripted::default()
    };
    let devices = scripted.devices.clone();
    let mut live = Live::new(scripted);
    live.open(1, &CameraDevice::Default);
    gate.reached();
    live.close(1);
    gate.open();
    live.rest();
    assert_eq!(devices.log(), NOTHING);
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn a_device_being_closed_is_opened_again_only_after_that_and_another_at_once() {
    let gate = Arc::new(Gate::default());
    let closes = gate.clone();
    let scripted = Scripted {
        closes: Arc::new(move |name| {
            if name == "a" {
                closes.pass();
            }
        }),
        ..Scripted::default()
    };
    let devices = scripted.devices.clone();
    let system = Arc::new(scripted);
    let (media, news) = LiveCameraMedia::with(system.clone());
    let mut live = Live { media, news };
    live.open(1, &named("a"));
    assert_eq!(live.device_news(1), READY);
    // It cannot have waited: the close is held up until the gate opens.
    live.close(1);
    gate.reached();
    for id in [2, 3] {
        live.open(id, &named("a"));
    }
    live.open(4, &CameraDevice::Synthetic);
    assert_eq!(live.device_news(4), READY);
    assert_eq!(devices.log(), ["open a", "open drawn"]);
    // One that waits for the device can be let go of, and its thread ends: what is left holds the
    // machine three times, the test, the media side and the thread that opens the other.
    live.close(2);
    soon("the end of its thread", || Arc::strong_count(&system) == 3);
    live.close(4);
    gate.open();
    assert_eq!(live.device_news(3), READY);
    let log = devices.log();
    let at = |line: &str| log.iter().rposition(|it| it == line).unwrap();
    assert!(at("close a") < at("open a"), "{log:?}");
    live.close(3);
    live.rest();
    let opened = |line: &&String| *line == "open a";
    assert_eq!(devices.log().iter().filter(opened).count(), 2);
    assert_eq!(live.told(), NOTHING);
}

#[test]
fn a_media_side_let_go_of_ends_what_it_was_making_without_waiting() {
    let gate = Arc::new(Gate::default());
    let opens = gate.clone();
    let scripted = Scripted {
        opens: Box::new(move |name, _| {
            if name == "b" {
                opens.pass();
            }
            Ok(())
        }),
        ..Scripted::default()
    };
    let devices = scripted.devices.clone();
    let mut live = Live::new(scripted);
    let mut node = StandInNode::new(&router());
    live.open_engine(SenderId(4), &mut node);
    live.open(1, &named("a"));
    while !matches!(live.next(), CameraInput::Device(CameraId(1), READY)) {}
    live.media.start(SenderId(4), CameraId(1)).unwrap();
    live.open(2, &named("b"));
    gate.reached();

    let Live { media, mut news } = live;
    drop(media);
    devices.until(&["open a", "open b", "close a"]);
    gate.open();
    // The channel ends with the last thread that could tell something.
    let deadline = Instant::now() + SOON;
    loop {
        assert!(Instant::now() < deadline, "something is left");
        match news.try_recv() {
            Ok(input) => assert!(
                !matches!(input, CameraInput::Device(CameraId(2), _)),
                "{input:?}"
            ),
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(1)),
        }
    }
    devices.until(&["open a", "open b", "close a", "close b"]);
}

// ─── What never comes back ───────────────────────────────────────

#[test]
fn a_camera_whose_device_hangs_is_off_with_its_key_id_back_after_the_limit() {
    let scripted = Scripted::default();
    let (hangs, stuck) = (scripted.hangs.clone(), scripted.stuck.clone());
    let mut call = Call::live(scripted);
    stuck.store(true, Ordering::SeqCst);
    hangs.reached();
    // The engine's source is in the device, so neither closes.
    call.world.stop();
    call.until("the node has it back", |world| {
        world.server.transports.is_empty()
    });
    assert!(call.world.camera.is_closing());
    assert_eq!(call.world.keys.held.len(), 1);
    assert_eq!(call.world.next_deadline(), CLOSE_LIMIT);
    assert!(call.world.keys.held.is_empty());
    assert_eq!(call.world.camera.shown, ShareState::Off);
    assert!(!call.world.media.media.is_at_rest(), "it is left behind");

    // Should it come back after all, that is no news to the camera.
    hangs.open();
    call.until("nothing is left", |world| world.media.media.is_at_rest());
    call.until("it was told of", |world| world.inbox.is_empty());
    call.world.assert_clean("closed late");
}

/// Set for the process that is to exit with cameras that neither open nor close.
const EXITING: &str = "PYLON_TEST_EXIT_WITH_STUCK_CAMERAS";

#[test]
fn a_process_with_cameras_and_an_engine_that_never_open_or_close_exits() {
    if std::env::var_os(EXITING).is_some() {
        let gate = Arc::new(Gate::default());
        let (opens, closes) = (gate.clone(), gate.clone());
        let scripted = Scripted {
            opens: Box::new(move |name, _| {
                if name == "c" {
                    opens.pass();
                }
                Ok(())
            }),
            closes: Arc::new(move |_| closes.pass()),
            ..Scripted::default()
        };
        let (hangs, stuck) = (scripted.hangs.clone(), scripted.stuck.clone());
        let mut live = Live::new(scripted);
        // One is closing, one is read by an engine, and one opens.
        live.open(1, &named("a"));
        assert_eq!(live.device_news(1), READY);
        live.open(2, &named("b"));
        assert_eq!(live.device_news(2), READY);
        let mut node = StandInNode::new(&router());
        live.open_engine(SenderId(4), &mut node);
        live.media.start(SenderId(4), CameraId(2)).unwrap();
        stuck.store(true, Ordering::SeqCst);
        hangs.reached();
        live.open(3, &named("c"));
        gate.reached();
        // Within a runtime, as in a call: a runtime waits for its own threads when it ends.
        let runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = { runtime }.build().unwrap();
        runtime.block_on(async { drop(live) });
        drop(runtime);
        soon("both at the gate", || gate.came.load(Ordering::SeqCst) == 2);
        return;
    }
    let (_, module) = module_path!().split_once("::").unwrap();
    let test =
        format!("{module}::a_process_with_cameras_and_an_engine_that_never_open_or_close_exits");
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
fn an_ice_restart_goes_to_the_engine_which_tells_how_it_ended() {
    let mut live = Live::new(Scripted::default());
    let mut node = StandInNode::new(&router());
    let id = SenderId(4);
    live.open_engine(id, &mut node);
    // A second one ends the first, whatever the node makes of them.
    let ice = node.transport()["ice_parameters"].clone();
    for _ in 0..2 {
        live.media.restart_ice(id, &ice).unwrap();
    }
    loop {
        if let CameraInput::Engine(of, event) = live.next()
            && let Event::Call(CallNews::IceRestart(outcome)) = *event
        {
            assert_eq!((of, outcome), (id, IceRestartOutcome::Superseded));
            break;
        }
    }
    live.media.close_engine(id);
    live.rest();
}

#[test]
fn a_closing_engine_tells_nothing_more_but_that_it_closed() {
    let mut live = Live::new(Scripted::default());
    let mut node = StandInNode::new(&router());
    let id = SenderId(4);
    live.open_engine(id, &mut node);
    assert!(
        matches!(live.next(), CameraInput::Engine(_, event) if matches!(*event, Event::Connected))
    );
    live.media.close_engine(id);
    live.told();
    for refused in [
        live.media.set_paused(id, true),
        live.media.set_preview_tap(id, None),
    ] {
        assert_eq!(refused, Err("there is no such engine".into()));
    }
    live.rest();
    let told = live.told();
    assert!(
        told.is_empty() || told == ["EngineClosed(SenderId(4))"],
        "{told:?}"
    );
}
