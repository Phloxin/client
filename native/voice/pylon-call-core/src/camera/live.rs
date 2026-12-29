// The camera's devices and engines as they are on this machine: what the camera's state machine
// asks for by number is opened, held and closed here.
//
// Who holds what:
// - `LiveCameraMedia`, on the call's task, holds each engine, and with the threads that open and
//   close cameras it shares the `Desk`: each camera under the number the machine gave it, and which
//   devices are still to close.
// - A source over a camera holds that camera too (`OpenCamera`), so the camera outlives the source
//   and a source outlives the camera's close, which ends it. The source is made, with its encoders,
//   on the engine's source thread (`Pictures`), and goes there.
//
// Which thread ends which, since the call's task waits for none of it:
// - A camera is opened on a thread of its own. Let go of meanwhile, it is closed on that thread as
//   soon as it is open, and nobody hears of it.
// - An open camera is closed on a thread made for that, whatever source runs on it. A device being
//   closed is opened again only after that: a system may give it to one at a time.
// - An engine is closed on a thread made for that, which waits for the engine's threads. The thread
//   that hands on the engine's events ends with the engine's channel.
// - None of these threads is waited for by anybody. One that never comes back, stuck in a driver,
//   keeps what it holds until the process ends, and holds up neither the leave nor the end of the
//   process: they are plain threads, not the runtime's blocking ones, which a runtime waits for
//   when it ends.
//
// News goes to one channel. Once the machine has let go of a number nothing more is sent under it,
// but for the `EngineClosed` it waits for.

use std::{
    collections::HashMap,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
};

use pylon_media::{
    Engine, Error, Event, FrameSink, ICE_RESTART_LIMIT, LayerCaps, Layers, OpenParams, Opened,
    PreviewTap, Source, SourceControl, open_in_call,
    video::camera::{self, CameraEvent, CameraInfo, CameraSource, OpenCamera},
};
use pylon_voice_e2ee::SendingKey;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, warn};

use super::{CameraDevice, CameraId, CameraInput, CameraMedia, DeviceNews, SenderId};

/// Tells what a device has to say, from the device's threads.
pub(super) type News = Box<dyn Fn(CameraEvent) + Send + Sync>;

/// The cameras of this machine, apart from the rest so that a test can hold any of it up or let it
/// fail. Both may take long.
pub(super) trait System: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<CameraInfo>, String>;
    /// Opens the camera `id`, or the drawn one without.
    fn open(&self, id: Option<&str>, news: News) -> Result<Box<dyn camera::Camera>, String>;
}

fn text<T>(result: Result<T, Error>) -> Result<T, String> {
    result.map_err(|error| error.to_string())
}

/// This machine.
struct Machine;

impl System for Machine {
    fn list(&self) -> Result<Vec<CameraInfo>, String> {
        text(camera::list_cameras())
    }

    fn open(&self, id: Option<&str>, news: News) -> Result<Box<dyn camera::Camera>, String> {
        text(match id {
            Some(id) => camera::open_camera(id, news),
            None => camera::open_synthetic(news),
        })
    }
}

/// The threads that do what takes time.
#[derive(Clone, Default)]
struct Work(Arc<()>);

impl Work {
    /// Does `work` on a thread of its own. Without one, `work` and what it holds are dropped here.
    fn begin(&self, name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let held = self.clone();
        thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                work();
                drop(held);
            })
            .map(drop)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the news of one engine goes, until the machine lets go of it.
#[derive(Clone)]
pub(super) struct Line(Arc<Mutex<Option<UnboundedSender<CameraInput>>>>);

impl Line {
    pub(super) fn new(out: &UnboundedSender<CameraInput>) -> Self {
        Self(Arc::new(Mutex::new(Some(out.clone()))))
    }

    fn send(&self, input: CameraInput) {
        if let Some(out) = &*lock(&self.0) {
            // With nobody left to read it, nobody needs it.
            let _ = out.send(input);
        }
    }

    /// Nothing is sent any more once this returns.
    fn cut(&self) {
        *lock(&self.0) = None;
    }
}

/// How far a camera is.
enum Stage {
    /// Which device it is, or whether that one is free, is still being found out.
    Waiting,
    /// This device opens.
    Opening(Option<String>),
    Open(Option<String>, OpenCamera),
}

impl Stage {
    fn device(&self) -> Option<&Option<String>> {
        match self {
            Stage::Waiting => None,
            Stage::Opening(device) | Stage::Open(device, _) => Some(device),
        }
    }
}

/// A camera the machine has not let go of.
struct Place {
    stage: Stage,
    /// The rate its device named, for the encoders.
    fps: u32,
    /// Its `Ready`, while the camera is not here yet: the machine asks for a source at once then.
    ready: Option<DeviceNews>,
    /// It said that it ended: nothing comes after that.
    ended: bool,
}

/// The cameras, and what the threads that open and close them wait for.
struct Desk {
    places: Mutex<Places>,
    /// A device is closed, or a camera was let go of.
    changed: Condvar,
    out: UnboundedSender<CameraInput>,
}

#[derive(Default)]
struct Places {
    cameras: HashMap<CameraId, Place>,
    /// The devices of cameras let go of that are not closed yet.
    closing: Vec<Option<String>>,
}

/// A device that is to close, until this is dropped.
struct Closing<'a> {
    desk: &'a Desk,
    device: Option<String>,
}

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        let mut places = lock(&self.desk.places);
        if let Some(at) = places.closing.iter().position(|it| *it == self.device) {
            places.closing.swap_remove(at);
        }
        self.desk.changed.notify_all();
    }
}

impl Desk {
    /// Under the lock of the places, so that nothing is told of a camera once it was let go of.
    fn tell(&self, id: CameraId, place: &mut Place, news: DeviceNews) {
        if place.ended {
            return;
        }
        place.ended = matches!(news, DeviceNews::Ended(_) | DeviceNews::SameAs(_));
        let _ = self.out.send(CameraInput::Device(id, news));
    }

    /// What the device of `id` says.
    fn heard(&self, id: CameraId, event: CameraEvent) {
        let mut places = lock(&self.places);
        let Some(place) = places.cameras.get_mut(&id) else {
            return;
        };
        if let CameraEvent::Ready { fps, format, .. } = event {
            debug!(fps, format, "a camera gives pictures");
            place.fps = fps;
        }
        let news = event.into();
        match (&news, &place.stage) {
            (DeviceNews::Ready { .. }, Stage::Waiting | Stage::Opening(_)) => {
                place.ready = Some(news);
            }
            _ => self.tell(id, place, news),
        }
    }

    /// Waits until `device` is closed by whoever had it, and takes it for `id`. False once `id` was
    /// let go of, or when another live camera already holds `device` (told as `DeviceNews::SameAs`
    /// while leaving `id` in `Stage::Waiting`).
    fn take_device(&self, id: CameraId, device: &Option<String>) -> bool {
        let mut places = lock(&self.places);
        loop {
            if !places.cameras.contains_key(&id) {
                return false;
            }
            if device.is_some() {
                let existing = places.cameras.iter().find_map(|(&other_id, other)| {
                    (other_id != id && !other.ended && other.stage.device() == Some(device))
                        .then_some(other_id)
                });
                if let Some(other_id) = existing {
                    let place = places.cameras.get_mut(&id).unwrap();
                    self.tell(id, place, DeviceNews::SameAs(other_id));
                    return false;
                }
            }
            if !places.closing.contains(device) {
                let place = places.cameras.get_mut(&id).unwrap();
                place.stage = Stage::Opening(device.clone());
                return true;
            }
            places = self
                .changed
                .wait(places)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Opens a camera for `id`, on the thread this is called on.
    fn open(self: &Arc<Self>, system: &dyn System, id: CameraId, device: &CameraDevice) {
        let device = match which(system, device) {
            Ok(device) => device,
            Err(reason) => {
                if let Some(place) = lock(&self.places).cameras.get_mut(&id) {
                    self.tell(id, place, DeviceNews::Ended(reason));
                }
                return;
            }
        };
        if !self.take_device(id, &device) {
            return;
        }
        let desk = self.clone();
        let news = Box::new(move |event| desk.heard(id, event));
        let opened = caught(|| system.open(device.as_deref(), news));

        let mut places = lock(&self.places);
        let Some(place) = places.cameras.get_mut(&id) else {
            // Let go of while it opened, which left the device among those to close.
            drop(places);
            let closing = Closing { desk: self, device };
            drop(opened);
            drop(closing);
            return;
        };
        match opened {
            Ok(camera) => {
                place.stage = Stage::Open(device, OpenCamera::new(camera));
                if let Some(ready) = place.ready.take() {
                    self.tell(id, place, ready);
                }
            }
            Err(reason) => {
                // There is no device to close.
                place.stage = Stage::Waiting;
                self.tell(id, place, DeviceNews::Ended(reason));
            }
        }
    }

    /// Lets go of `id`. Its camera if that is open: to be closed with `close`.
    fn let_go(&self, id: CameraId) -> Option<(Option<String>, OpenCamera)> {
        let mut places = lock(&self.places);
        let place = places.cameras.remove(&id)?;
        self.changed.notify_all();
        match place.stage {
            Stage::Waiting => None,
            Stage::Opening(device) => {
                places.closing.push(device);
                None
            }
            Stage::Open(device, camera) => {
                places.closing.push(device.clone());
                Some((device, camera))
            }
        }
    }

    fn close(&self, device: Option<String>, camera: OpenCamera) {
        let closing = Closing { desk: self, device };
        camera.close();
        drop(camera);
        drop(closing);
    }

    fn is_at_rest(&self) -> bool {
        let places = lock(&self.places);
        places.cameras.is_empty() && places.closing.is_empty()
    }
}

/// The id of the device that `device` stands for, none for the drawn one.
fn which(system: &dyn System, device: &CameraDevice) -> Result<Option<String>, String> {
    match device {
        CameraDevice::Named(id) => Ok(Some(id.clone())),
        CameraDevice::Synthetic => Ok(None),
        CameraDevice::Default => {
            let cameras = caught(|| system.list())?;
            let first = cameras.into_iter().next();
            first
                .map(|camera| Some(camera.id))
                .ok_or_else(|| "No Camera Detected.".into())
        }
    }
}

/// What `work` answers. A panic in it is an error, or it would be waited for for ever.
fn caught<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err("opening the camera panicked".into()))
}

/// The source of an engine: a `CameraSource`, made where it runs. Its encoders are neither opened
/// nor closed on the call's task that way, and one that cannot be made is a source that failed.
struct Pictures(Result<(OpenCamera, u32), String>);

impl Source for Pictures {
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        let made = match &self.0 {
            Ok((camera, fps)) => text(CameraSource::new(camera, *fps)),
            Err(reason) => Err(reason.clone()),
        };
        match made {
            Ok(mut source) => source.run(sink, control),
            Err(reason) => control.fail(reason),
        }
    }
}

struct Sending {
    engine: Engine,
    line: Line,
}

/// The real `CameraMedia`. Its news come out of the channel `new` returns, to be handed to
/// `Camera::input` in their order.
pub struct LiveCameraMedia {
    system: Arc<dyn System>,
    out: UnboundedSender<CameraInput>,
    desk: Arc<Desk>,
    engines: HashMap<SenderId, Sending>,
    work: Work,
}

impl LiveCameraMedia {
    /// Asks the machine nothing before a camera is asked for.
    pub fn new() -> (Self, UnboundedReceiver<CameraInput>) {
        Self::with(Arc::new(Machine))
    }

    pub(super) fn with(system: Arc<dyn System>) -> (Self, UnboundedReceiver<CameraInput>) {
        let (out, news) = unbounded_channel();
        let desk = Desk {
            places: Mutex::default(),
            changed: Condvar::new(),
            out: out.clone(),
        };
        let media = Self {
            system,
            out,
            desk: Arc::new(desk),
            engines: HashMap::new(),
            work: Work::default(),
        };
        (media, news)
    }

    /// `Engine::set_stream_preview` on the engine `id`.
    pub fn set_preview_tap(&self, id: SenderId, tap: Option<PreviewTap>) -> Result<(), String> {
        text(self.engine(id)?.set_stream_preview(tap))
    }

    /// Whether nothing is held or being done any more: no camera, no engine, and no thread that
    /// opens, watches or closes one.
    pub fn is_at_rest(&self) -> bool {
        self.engines.is_empty() && self.desk.is_at_rest() && Arc::strong_count(&self.work.0) == 1
    }

    fn engine(&self, id: SenderId) -> Result<&Engine, String> {
        let sending = self.engines.get(&id);
        sending
            .map(|sending| &sending.engine)
            .ok_or_else(|| "there is no such engine".into())
    }

    /// A source over the camera `id`. The engine is given one in any case: it tells that a source
    /// failed, and takes another in its place only after a first.
    fn source(&self, id: CameraId) -> Box<dyn Source> {
        let places = lock(&self.desk.places);
        let camera = match places.cameras.get(&id) {
            Some(Place {
                stage: Stage::Open(_, camera),
                fps,
                ..
            }) => Ok((camera.clone(), *fps)),
            _ => Err("the camera is not open".into()),
        };
        Box::new(Pictures(camera))
    }
}

/// Hands on an engine's events until its last one. A channel that ends before that is an engine
/// that panicked.
pub(super) fn hand_on(id: SenderId, events: mpsc::Receiver<Event>, line: &Line) {
    for event in events {
        let last = matches!(event, Event::Closed(_));
        line.send(CameraInput::Engine(id, Box::new(event)));
        if last {
            return;
        }
    }
    line.send(CameraInput::EngineLost(id));
}

impl CameraMedia for LiveCameraMedia {
    fn open_camera(&mut self, id: CameraId, device: &CameraDevice) -> Result<(), String> {
        let place = Place {
            stage: Stage::Waiting,
            fps: 0,
            ready: None,
            ended: false,
        };
        lock(&self.desk.places).cameras.insert(id, place);
        let (system, desk, device) = (self.system.clone(), self.desk.clone(), device.clone());
        self.work
            .begin("pylon-camera open", move || {
                desk.open(&*system, id, &device)
            })
            .map_err(|error| {
                self.desk.let_go(id);
                format!("no thread to open a camera on: {error}")
            })
    }

    fn close_camera(&mut self, id: CameraId) {
        let Some((device, camera)) = self.desk.let_go(id) else {
            return;
        };
        let (desk, closed) = (self.desk.clone(), (device.clone(), camera.clone()));
        let closing = self.work.begin("pylon-camera close", move || {
            let (device, camera) = closed;
            desk.close(device, camera);
            pylon_media::memory::reclaim_unused_heap();
        });
        if let Err(error) = closing {
            warn!(%error, "no thread to close a camera on: it was waited for");
            self.desk.close(device, camera);
            pylon_media::memory::reclaim_unused_heap();
        }
    }

    fn open_engine(&mut self, id: SenderId, params: OpenParams) -> Result<Opened, String> {
        let (engine, opened, events) = text(open_in_call(params, Layers::Two))?;
        let line = Line::new(&self.out);
        let news = line.clone();
        self.work
            .begin("pylon-camera events", move || hand_on(id, events, &news))
            .map_err(|error| format!("no thread for its events: {error}"))?;
        self.engines.insert(id, Sending { engine, line });
        Ok(opened)
    }

    fn single_layer(&mut self, id: SenderId) -> Result<Value, String> {
        text(self.engine(id)?.single_layer())
    }

    fn start(&mut self, id: SenderId, camera: CameraId) -> Result<(), String> {
        let source = self.source(camera);
        let sending = self.engines.get_mut(&id);
        let sending = sending.ok_or("there is no such engine")?;
        text(sending.engine.start(source))
    }

    fn replace_source(&mut self, id: SenderId, camera: CameraId) -> Result<(), String> {
        text(self.engine(id)?.replace_source(self.source(camera)))
    }

    fn set_key(&mut self, id: SenderId, key: &SendingKey) -> Result<(), String> {
        text(self.engine(id)?.set_key(key.format, key.epoch, key.key))
    }

    fn set_layers(&mut self, id: SenderId, caps: LayerCaps) -> Result<(), String> {
        text(self.engine(id)?.set_layers(caps))
    }

    fn set_paused(&mut self, id: SenderId, paused: bool) -> Result<(), String> {
        text(self.engine(id)?.set_paused(paused))
    }

    fn request_key_frame(&mut self, id: SenderId) -> Result<(), String> {
        text(self.engine(id)?.request_key_frame())
    }

    fn restart_ice(&mut self, id: SenderId, ice_parameters: &Value) -> Result<(), String> {
        let engine = self.engine(id)?;
        text(engine.restart_ice(ice_parameters, ICE_RESTART_LIMIT))
    }

    fn close_engine(&mut self, id: SenderId) {
        let Some(Sending { mut engine, line }) = self.engines.remove(&id) else {
            return;
        };
        line.cut();
        let out = self.out.clone();
        let closing = self.work.begin("pylon-camera close", move || {
            engine.close();
            drop(engine);
            pylon_media::memory::reclaim_unused_heap();
            let _ = out.send(CameraInput::EngineClosed(id));
        });
        if let Err(error) = closing {
            warn!(%error, "no thread to close an engine on: it was waited for");
            let _ = self.out.send(CameraInput::EngineClosed(id));
        }
    }
}

impl Drop for LiveCameraMedia {
    fn drop(&mut self) {
        for id in self.engines.keys().copied().collect::<Vec<_>>() {
            self.close_engine(id);
        }
        let cameras: Vec<CameraId> = lock(&self.desk.places).cameras.keys().copied().collect();
        for id in cameras {
            self.close_camera(id);
        }
    }
}
