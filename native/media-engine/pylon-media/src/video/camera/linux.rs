// Cameras on Linux: PipeWire's video sources, which the session manager makes of the machine's
// cameras. Asked for directly, or inside a sandbox (Flatpak, Snap) through the desktop portal's
// Camera, which asks the person once and then hands out a PipeWire connection of its own.
//
// Listing reads what PipeWire already knows and opens no device. An open camera has one thread, which
// runs PipeWire's loop: it copies each picture into a slot, where the newest wins, and notices when
// the camera goes. Whoever reads the camera converts or decodes only the pictures it takes.

use std::{
    cell::{Cell, RefCell},
    io::Cursor,
    os::fd::OwnedFd,
    rc::Rc,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use ashpd::desktop::{ResponseError, camera::Camera as Portal};
use pipewire as pw;
use pw::spa::{
    self,
    param::{
        ParamType,
        format::{MediaSubtype, MediaType},
        video::VideoFormat,
    },
    pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value, deserialize::PodDeserializer, serialize::PodSerializer},
    sys as spa_sys,
    utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes},
};

use super::{Camera, CameraEvent, CameraInfo, Colour, FrameMaker, I420Frame, Matrix, Mjpeg, Samples};
use crate::{
    Error,
    video::{Produced, software::picture::Plane, timing::CaptureClock},
};

/// PipeWire's class of what gives pictures.
const VIDEO_SOURCE: &str = "Video/Source";
/// The largest picture asked for, and the rate.
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const FPS: u32 = 30;
/// The slowest rate a camera is opened at.
const LEAST_FPS: u32 = 15;

/// PipeWire answers within this, or it is taken for hung.
const ANSWER: Duration = Duration::from_secs(3);
/// The same when the camera is being closed, which somebody waits for.
const LAST_ANSWER: Duration = Duration::from_millis(500);
/// A camera without its first picture after this has failed: some take seconds to start.
const FIRST_PICTURE: Duration = Duration::from_secs(8);
/// One that gave pictures and has given none, or none that can be read, for this long has failed.
const SILENCE: Duration = Duration::from_secs(5);
/// How often that is looked at.
const LOOK: Duration = Duration::from_millis(250);

/// How a camera ended whose connection to PipeWire did.
const LOST: &str = "the connection to PipeWire was lost";

fn error(text: impl Into<String>) -> Error {
    Error::Media(text.into())
}

pub(super) fn list_cameras() -> Result<Vec<CameraInfo>, Error> {
    let Some(way) = way()? else { return Ok(Vec::new()) };
    let connection = Connection::open(way).map_err(error)?;
    connection.answered(ANSWER).map_err(error)?;
    let nodes = connection.nodes.take();
    let found = nodes
        .into_iter()
        .filter(|node| match connection.modes(&node.global) {
            Ok(modes) => usable_camera_modes(&modes),
            Err(reason) => {
                tracing::debug!(camera = %node.info.id, %reason, "skipping video source whose cached formats cannot be queried");
                false
            }
        })
        .map(|node| (node.info, node.is_camera))
        .collect();
    Ok(in_order(found))
}

/// Whether a video source's cached `EnumFormat` modes include a decodable camera mode.
fn usable_camera_modes(modes: &[Mode]) -> bool {
    choose(modes).is_some()
}

/// The cameras in the order they are offered in, the first being the one opened when none is chosen:
/// what says that it is a camera before any other video source (a shared screen can be one).
fn in_order(mut found: Vec<(CameraInfo, bool)>) -> Vec<CameraInfo> {
    found.sort_by_key(|(_, is_camera)| !is_camera);
    found.into_iter().map(|(info, _)| info).collect()
}

pub(super) fn open_camera(id: &str, events: impl Fn(CameraEvent) + Send + Sync + 'static) -> Result<Box<dyn Camera>, Error> {
    let way = way()?.ok_or_else(|| error("No Camera Detected."))?;
    let slot = Arc::new(Slot::default());
    let (opened, answer) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("pylon-camera".into())
        .spawn({
            let (id, slot) = (id.to_owned(), slot.clone());
            move || run(&id, way, &slot, Rc::new(events), &opened)
        })
        .map_err(|e| error(format!("no thread for the camera: {e}")))?;
    // The thread waits for nothing without a limit, so it answers, or panics and drops its end.
    let (format, stop) = answer.recv().map_err(|_| error("opening the camera panicked"))?.map_err(error)?;
    let open = Open { stop, thread: Some(thread) };
    let decoder = match format {
        Format::Mjpg => Decoder::Mjpg(Mjpeg::new()?),
        _ => Decoder::Raw(FrameMaker::new()),
    };
    Ok(Box::new(LinuxCamera { reader: Reader { slot, taken: Picture::default(), decoder }, _open: open }))
}

/// How PipeWire is reached.
enum Way {
    Direct,
    /// The connection the portal gave.
    Portal(OwnedFd),
}

/// `None` when the portal says that there is no camera.
fn way() -> Result<Option<Way>, Error> {
    if !ashpd::is_sandboxed() {
        return Ok(Some(Way::Direct));
    }
    let remote = async_io::block_on(async {
        let portal = Portal::new().await?;
        if !portal.is_present().await? {
            return Ok(None);
        }
        // The person is asked the first time; the portal remembers the answer.
        portal.request_access(Default::default()).await?.response()?;
        portal.open_pipe_wire_remote(Default::default()).await.map(Some)
    });
    match remote {
        Ok(remote) => Ok(remote.map(Way::Portal)),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Err(error("the use of the camera was not allowed")),
        Err(e) => Err(error(format!("the desktop's camera portal: {e}"))),
    }
}

/// An open camera: what its thread puts into the slot. Its thread ends with it, after the reader.
struct LinuxCamera {
    reader: Reader,
    _open: Open,
}

impl Camera for LinuxCamera {
    fn next(&mut self, until: Instant) -> Result<Produced<I420Frame>, Error> {
        self.reader.next(until)
    }
}

/// The camera's thread. Dropping this ends it, and with it the stream.
struct Open {
    stop: pw::channel::Sender<Stop>,
    thread: Option<JoinHandle<()>>,
}

struct Stop;

impl Drop for Open {
    fn drop(&mut self) {
        // It cannot be sent only when the thread has ended.
        let _ = self.stop.send(Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// What a camera gives, and which of it is asked for.

/// The formats a camera is opened in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Yuy2,
    Nv12,
    I420,
    Mjpg,
}

impl Format {
    const ALL: [Format; 4] = [Format::Yuy2, Format::Nv12, Format::I420, Format::Mjpg];

    fn name(self) -> &'static str {
        match self {
            Format::Yuy2 => "YUY2",
            Format::Nv12 => "NV12",
            Format::I420 => "I420",
            Format::Mjpg => "MJPG",
        }
    }

    /// Its name in PipeWire, none for what is compressed.
    fn raw(self) -> Option<Id> {
        let format = match self {
            Format::Yuy2 => VideoFormat::YUY2,
            Format::Nv12 => VideoFormat::NV12,
            Format::I420 => VideoFormat::I420,
            Format::Mjpg => return None,
        };
        Some(Id(format.as_raw()))
    }

    fn subtype(self) -> Id {
        Id(if self == Format::Mjpg { MediaSubtype::Mjpg } else { MediaSubtype::Raw }.as_raw())
    }
}

/// One way a camera can give its pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mode {
    format: Format,
    size: Rectangle,
    /// As the camera states it, to be asked for in the same words.
    rate: Option<Fraction>,
    /// To the nearest whole; a camera that states no rate is taken for one of `FPS`.
    fps: u32,
}

fn read(pod: &Pod) -> Option<Object> {
    match PodDeserializer::deserialize_any_from(pod.as_bytes()) {
        Ok((_, Value::Object(object))) => Some(object),
        _ => None,
    }
}

fn property(object: &Object, key: u32) -> Option<&Value> {
    object.properties.iter().find(|property| property.key == key).map(|property| &property.value)
}

fn ids(value: Option<&Value>) -> Vec<Id> {
    match value {
        Some(Value::Id(id)) => vec![*id],
        Some(Value::Choice(ChoiceValue::Id(Choice(_, ChoiceEnum::None(id))))) => vec![*id],
        Some(Value::Choice(ChoiceValue::Id(Choice(_, ChoiceEnum::Enum { alternatives, .. })))) => alternatives.clone(),
        _ => Vec::new(),
    }
}

/// `wanted`, or the nearest a range has for it: from `min` in steps of `step`.
fn within(wanted: u32, min: u32, max: u32, step: u32) -> u32 {
    let nearest = wanted.clamp(min, max.max(min));
    nearest - (nearest - min) % step.max(1)
}

fn sizes(value: Option<&Value>) -> Vec<Rectangle> {
    let ranged = |min: &Rectangle, max: &Rectangle, step: Rectangle| {
        vec![Rectangle {
            width: within(WIDTH, min.width, max.width, step.width),
            height: within(HEIGHT, min.height, max.height, step.height),
        }]
    };
    match value {
        Some(Value::Rectangle(size)) => vec![*size],
        Some(Value::Choice(ChoiceValue::Rectangle(Choice(_, choice)))) => match choice {
            ChoiceEnum::None(size) => vec![*size],
            ChoiceEnum::Enum { alternatives, .. } => alternatives.clone(),
            // Even sides, which 4:2:0 has.
            ChoiceEnum::Range { min, max, .. } => ranged(min, max, Rectangle { width: 2, height: 2 }),
            ChoiceEnum::Step { min, max, step, .. } => ranged(min, max, *step),
            ChoiceEnum::Flags { .. } => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// To the nearest whole: 30000/1001 is 30. None for a rate that is not stated.
fn whole_rate(rate: Fraction) -> Option<u32> {
    (rate.num > 0 && rate.denom > 0).then(|| (f64::from(rate.num) / f64::from(rate.denom)).round() as u32)
}

fn stepped_rate(min: Fraction, max: Fraction, step: Fraction, target: u32) -> Option<Fraction> {
    if min.denom == 0 || max.denom == 0 || step.denom == 0 || step.num == 0 {
        return None;
    }
    let gcd = |mut a: u128, mut b: u128| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a.max(1)
    };
    let lcm = |a: u128, b: u128| (a / gcd(a, b)).checked_mul(b);
    let common = lcm(lcm(u128::from(min.denom), u128::from(max.denom))?, u128::from(step.denom))?;
    let min_v = u128::from(min.num).checked_mul(common / u128::from(min.denom))?;
    let max_v = u128::from(max.num).checked_mul(common / u128::from(max.denom))?;
    let step_v = u128::from(step.num).checked_mul(common / u128::from(step.denom))?;
    if min_v > max_v {
        return Some(min);
    }
    let target_v = u128::from(target).checked_mul(common)?;
    let clamped = target_v.clamp(min_v, max_v);
    let picked_v = min_v + (clamped - min_v) / step_v * step_v;
    let g = gcd(picked_v, common);
    Some(Fraction { num: u32::try_from(picked_v / g).ok()?, denom: u32::try_from(common / g).ok()? })
}

fn rates(value: Option<&Value>) -> Vec<(Option<Fraction>, u32)> {
    let ranged = |min: Fraction, max: Fraction| {
        let is_over = |rate: Fraction| rate.denom > 0 && u64::from(rate.num) > u64::from(FPS) * u64::from(rate.denom);
        let is_under = |rate: Fraction| rate.denom > 0 && u64::from(rate.num) < u64::from(FPS) * u64::from(rate.denom);
        vec![if is_over(min) { min } else if is_under(max) { max } else { Fraction { num: FPS, denom: 1 } }]
    };
    let stated = match value {
        Some(Value::Fraction(rate)) => vec![*rate],
        Some(Value::Choice(ChoiceValue::Fraction(Choice(_, choice)))) => match choice {
            ChoiceEnum::None(rate) => vec![*rate],
            ChoiceEnum::Enum { alternatives, .. } => alternatives.clone(),
            ChoiceEnum::Range { min, max, .. } => ranged(*min, *max),
            ChoiceEnum::Step { min, max, step, .. } => {
                stepped_rate(*min, *max, *step, FPS).map(|rate| vec![rate]).unwrap_or_else(|| ranged(*min, *max))
            }
            ChoiceEnum::Flags { .. } => Vec::new(),
        },
        _ => return vec![(None, FPS)],
    };
    stated.into_iter().map(|rate| (Some(rate), whole_rate(rate).unwrap_or(FPS))).collect()
}

/// The modes in one of the camera's formats that can be taken.
fn modes(pod: &Pod) -> Vec<Mode> {
    let Some(object) = read(pod) else { return Vec::new() };
    // With a modifier the pictures are the GPU's alone; what a camera has in memory it lists without.
    if property(&object, spa_sys::SPA_FORMAT_VIDEO_modifier).is_some() || !ids(property(&object, spa_sys::SPA_FORMAT_mediaType)).contains(&Id(MediaType::Video.as_raw())) {
        return Vec::new();
    }
    let subtypes = ids(property(&object, spa_sys::SPA_FORMAT_mediaSubtype));
    let raw = ids(property(&object, spa_sys::SPA_FORMAT_VIDEO_format));
    let formats = Format::ALL.into_iter().filter(|format| subtypes.contains(&format.subtype()) && format.raw().is_none_or(|id| raw.contains(&id)));
    let (sizes, rates) = (sizes(property(&object, spa_sys::SPA_FORMAT_VIDEO_size)), rates(property(&object, spa_sys::SPA_FORMAT_VIDEO_framerate)));
    formats
        .flat_map(|format| sizes.iter().flat_map({ let rates = &rates; move |size| rates.iter().map(move |(rate, fps)| Mode { format, size: *size, rate: *rate, fps: *fps }) }))
        .collect()
}

/// 1280x720 at 30 or more, not compressed before MJPG; else the largest picture within that size at 15
/// or more. Of the same size the rate nearest to 30 wins, a higher one before a lower one.
fn choose(modes: &[Mode]) -> Option<Mode> {
    let fits = |mode: &&Mode| {
        let Rectangle { width, height } = mode.size;
        (2..=WIDTH).contains(&width) && (2..=HEIGHT).contains(&height) && mode.fps >= LEAST_FPS
    };
    // The first of equals: the camera's own order.
    modes.iter().filter(fits).copied().min_by_key(|mode| {
        let area = mode.size.width * mode.size.height;
        let slower = FPS.saturating_sub(mode.fps);
        (std::cmp::Reverse(area), slower, mode.format == Format::Mjpg, mode.fps)
    })
}

fn serialize(object: Object) -> Result<Vec<u8>, String> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .map_err(|e| format!("pod: {e:?}"))
}

fn stated(key: u32, value: Value) -> Property {
    Property { key, flags: PropertyFlags::empty(), value }
}

/// What the stream takes: `mode` and nothing else, so that the choice stays ours.
fn offer(mode: &Mode) -> Result<Vec<u8>, String> {
    let mut properties = vec![
        stated(spa_sys::SPA_FORMAT_mediaType, Value::Id(Id(MediaType::Video.as_raw()))),
        stated(spa_sys::SPA_FORMAT_mediaSubtype, Value::Id(mode.format.subtype())),
    ];
    properties.extend(mode.format.raw().map(|id| stated(spa_sys::SPA_FORMAT_VIDEO_format, Value::Id(id))));
    properties.push(stated(spa_sys::SPA_FORMAT_VIDEO_size, Value::Rectangle(mode.size)));
    properties.extend(mode.rate.map(|rate| stated(spa_sys::SPA_FORMAT_VIDEO_framerate, Value::Fraction(rate))));
    serialize(Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties })
}

/// Buffers in memory, each with a header that says when its picture was taken.
fn buffers() -> Result<[Vec<u8>; 2], String> {
    // As flags, any of which will do: a plain number would have to be the camera's own exactly.
    let types = (1 << spa_sys::SPA_DATA_MemFd) | (1 << spa_sys::SPA_DATA_MemPtr);
    let types = Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Flags { default: types, flags: Vec::new() })));
    let buffers = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![stated(spa_sys::SPA_PARAM_BUFFERS_dataType, types)],
    };
    let header = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            stated(spa_sys::SPA_PARAM_META_type, Value::Id(Id(spa_sys::SPA_META_Header))),
            stated(spa_sys::SPA_PARAM_META_size, Value::Int(size_of::<spa_sys::spa_meta_header>() as i32)),
        ],
    };
    Ok([serialize(buffers)?, serialize(header)?])
}

/// The colours a format agreed on says its samples are in.
fn colour(format: &Object) -> Colour {
    let says = |key: u32, id: u32| ids(property(format, key)).first() == Some(&Id(id));
    Colour {
        matrix: if says(spa_sys::SPA_FORMAT_VIDEO_colorMatrix, spa_sys::SPA_VIDEO_COLOR_MATRIX_BT709) { Matrix::Bt709 } else { Colour::UNSTATED.matrix },
        full_range: says(spa_sys::SPA_FORMAT_VIDEO_colorRange, spa_sys::SPA_VIDEO_COLOR_RANGE_0_255),
    }
}

// The slot between the camera's thread and whoever reads the camera.

/// A picture as the camera gave it.
struct Picture {
    bytes: Vec<u8>,
    /// Where in `bytes` each block of memory begins that it came in, and how far apart its lines are,
    /// 0 when the camera does not say.
    blocks: Vec<(usize, usize)>,
    size: Rectangle,
    format: Format,
    colour: Colour,
    at: Instant,
}

impl Default for Picture {
    fn default() -> Picture {
        Picture { bytes: Vec::new(), blocks: Vec::new(), size: Rectangle { width: 0, height: 0 }, format: Format::Mjpg, colour: Colour::UNSTATED, at: Instant::now() }
    }
}

impl Picture {
    /// Plane `n` of `width` by `height` samples: a block of its own, or behind the plane before it.
    fn plane(&self, n: usize, width: usize, height: usize) -> Result<Plane<'_>, Error> {
        let lines = self.size.height as usize;
        let short = || error("a camera's picture is shorter than its size");
        let (begin, end, stride) = match (self.blocks.as_slice(), n) {
            ([], _) => return Err(short()),
            (&[(begin, stride)], 0) => (begin, self.bytes.len(), stride.max(width)),
            (&[(begin, stride)], n) => {
                // All in one block: chroma has the luma's lines, or half as long ones for I420.
                let luma = stride.max(self.size.width as usize);
                match self.format {
                    Format::I420 => (begin + luma * lines + (n - 1) * luma.div_ceil(2) * height, self.bytes.len(), luma.div_ceil(2)),
                    _ => (begin + luma * lines, self.bytes.len(), luma),
                }
            }
            (blocks, n) => {
                let &(begin, stride) = blocks.get(n).ok_or_else(short)?;
                let end = blocks.get(n + 1).map_or(self.bytes.len(), |&(next, _)| next);
                (begin, end, stride.max(width))
            }
        };
        let bytes = self.bytes.get(begin..end).ok_or_else(short)?;
        Ok(Plane { width, height, stride, bytes })
    }
}

enum Decoder {
    Raw(FrameMaker),
    Mjpg(Mjpeg),
}

impl Decoder {
    fn frame(&mut self, picture: &Picture) -> Result<I420Frame, Error> {
        let maker = match self {
            Decoder::Mjpg(mjpeg) => return mjpeg.decode(&picture.bytes, picture.at),
            Decoder::Raw(maker) => maker,
        };
        let (width, height) = (picture.size.width as usize, picture.size.height as usize);
        let (half, lines) = (width.div_ceil(2), height.div_ceil(2));
        let samples = match picture.format {
            Format::Yuy2 => Samples::Yuy2(picture.plane(0, 2 * width, height)?),
            Format::Nv12 => Samples::Nv12 { y: picture.plane(0, width, height)?, uv: picture.plane(1, 2 * half, lines)? },
            Format::I420 => Samples::I420([picture.plane(0, width, height)?, picture.plane(1, half, lines)?, picture.plane(2, half, lines)?]),
            Format::Mjpg => return Err(error("a compressed picture from a camera that was to give others")),
        };
        maker.frame(&samples, picture.colour, picture.at)
    }
}

/// How a camera ended by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Over {
    /// It went away.
    Gone(String),
    Failed(String),
}

/// Pictures that could not be read, with no readable one since the first.
#[derive(Clone, Debug)]
struct Unreadable {
    first: Instant,
    last: Instant,
    reason: String,
}

#[derive(Default)]
struct State {
    picture: Picture,
    /// Nobody has taken the picture.
    fresh: bool,
    unreadable: Option<Unreadable>,
    over: Option<Over>,
}

#[derive(Default)]
struct Slot {
    state: Mutex<State>,
    changed: Condvar,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts in a picture, written by `write`, in place of one that nobody took.
    fn put(&self, write: impl FnOnce(&mut Picture)) {
        let mut state = self.lock();
        write(&mut state.picture);
        state.fresh = true;
        self.changed.notify_all();
    }

    fn end(&self, over: Over) {
        self.lock().over.get_or_insert(over);
        self.changed.notify_all();
    }
}

/// Reads the pictures out of the slot.
struct Reader {
    slot: Arc<Slot>,
    /// The picture taken last: its memory goes back into the slot for the next one.
    taken: Picture,
    decoder: Decoder,
}

impl Reader {
    fn next(&mut self, until: Instant) -> Result<Produced<I420Frame>, Error> {
        loop {
            let mut state = self.slot.lock();
            loop {
                match &state.over {
                    Some(Over::Gone(_)) => return Ok(Produced::End),
                    Some(Over::Failed(reason)) => return Err(error(reason.clone())),
                    None => {}
                }
                if std::mem::take(&mut state.fresh) {
                    std::mem::swap(&mut state.picture, &mut self.taken);
                    break;
                }
                let now = Instant::now();
                if now >= until {
                    return Ok(Produced::Idle);
                }
                state = self.slot.changed.wait_timeout(state, until - now).unwrap_or_else(PoisonError::into_inner).0;
            }
            drop(state);
            let frame = self.decoder.frame(&self.taken);
            let mut state = self.slot.lock();
            match frame {
                Ok(frame) => {
                    state.unreadable = None;
                    return Ok(Produced::Frame(frame));
                }
                // That picture is passed over; the camera's thread judges a run of them.
                Err(e) => {
                    let (now, reason) = (Instant::now(), e.to_string());
                    tracing::debug!(%reason, "a camera's picture was passed over");
                    let first = state.unreadable.as_ref().map_or(now, |before| before.first);
                    state.unreadable = Some(Unreadable { first, last: now, reason });
                }
            }
        }
    }
}

/// Why a camera that is still there has failed, if it has: opened at `opened`, its newest picture came
/// at `last`.
fn failure(opened: Instant, last: Option<Instant>, unreadable: Option<&Unreadable>, now: Instant) -> Option<String> {
    let since = |at: Instant| now.saturating_duration_since(at);
    match (last, unreadable) {
        (None, _) if since(opened) >= FIRST_PICTURE => Some(format!("the camera gave no picture within {} s", FIRST_PICTURE.as_secs())),
        (Some(last), _) if since(last) >= SILENCE => Some(format!("the camera has given no picture for {} s", SILENCE.as_secs())),
        (_, Some(run)) if run.last.saturating_duration_since(run.first) >= SILENCE => Some(format!("the camera's pictures cannot be read: {}", run.reason)),
        _ => None,
    }
}

// PipeWire.

/// A video source.
struct Node {
    info: CameraInfo,
    /// It says itself that it is a camera.
    is_camera: bool,
    global: pw::registry::GlobalObject<pw::properties::PropertiesBox>,
}

fn node(global: &pw::registry::GlobalObject<&spa::utils::dict::DictRef>) -> Option<Node> {
    let props = global.props.filter(|props| global.type_ == pw::types::ObjectType::Node && props.get(*pw::keys::MEDIA_CLASS) == Some(VIDEO_SOURCE))?;
    let id = props.get(*pw::keys::NODE_NAME)?.to_owned();
    let name = [*pw::keys::NODE_DESCRIPTION, "node.nick"].into_iter().find_map(|key| props.get(key)).unwrap_or(&id).to_owned();
    Some(Node { info: CameraInfo { id, name }, is_camera: props.get(*pw::keys::MEDIA_ROLE) == Some("Camera"), global: global.to_owned() })
}

fn answered_at_least(answered: Option<i32>, asked: i32) -> bool {
    answered.is_some_and(|seq| seq.wrapping_sub(asked) >= 0)
}

/// A connection to PipeWire, used on one thread, with the video sources it has.
struct Connection {
    // In the order they are dropped in: what listens before what it listens to.
    _registry_listener: pw::registry::Listener,
    _core_listener: pw::core::Listener,
    nodes: Rc<RefCell<Vec<Node>>>,
    registry: pw::registry::RegistryRc,
    core: pw::core::CoreRc,
    mainloop: pw::main_loop::MainLoopRc,
    end: End,
    /// The number of the last question that was answered.
    answered: Rc<Cell<Option<i32>>>,
}

/// How the connection or the camera ended, said once; it ends the loop.
#[derive(Clone)]
struct End {
    over: Rc<RefCell<Option<Over>>>,
    mainloop: pw::main_loop::MainLoopRc,
}

impl End {
    fn say(&self, over: Over) {
        self.over.borrow_mut().get_or_insert(over);
        self.mainloop.quit();
    }

    fn is_said(&self) -> bool {
        self.over.borrow().is_some()
    }

    fn check(&self) -> Result<(), String> {
        match &*self.over.borrow() {
            Some(Over::Gone(reason) | Over::Failed(reason)) => Err(reason.clone()),
            None => Ok(()),
        }
    }
}

impl Connection {
    fn open(way: Way) -> Result<Connection, String> {
        let failed = |e: pw::Error| format!("PipeWire cannot be reached: {e}");
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(failed)?;
        let context = pw::context::ContextRc::new(&mainloop, None).map_err(failed)?;
        let core = match way {
            Way::Direct => context.connect_rc(None),
            Way::Portal(remote) => context.connect_fd_rc(remote, None),
        }
        .map_err(failed)?;
        let registry = core.get_registry_rc().map_err(failed)?;
        let (nodes, answered) = (Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(None)));
        let end = End { over: Rc::default(), mainloop: mainloop.clone() };

        let core_listener = core
            .add_listener_local()
            .done({
                let (answered, mainloop) = (answered.clone(), mainloop.clone());
                move |id, seq| {
                    if id == pw::core::PW_ID_CORE {
                        answered.set(Some(seq.seq()));
                        mainloop.quit();
                    }
                }
            })
            .error({
                let end = end.clone();
                move |id, _seq, res, message| {
                    tracing::debug!(id, res, message, "PipeWire error");
                    // About the core itself only a lost connection is the end.
                    if id == pw::core::PW_ID_CORE && res == -libc::EPIPE {
                        end.say(Over::Failed(LOST.into()));
                    }
                }
            })
            .register();
        let registry_listener = registry
            .add_listener_local()
            .global({
                let nodes = nodes.clone();
                move |global| nodes.borrow_mut().extend(node(global))
            })
            .global_remove({
                let nodes = nodes.clone();
                move |id| nodes.borrow_mut().retain(|node: &Node| node.global.id != id)
            })
            .register();
        Ok(Connection { _registry_listener: registry_listener, _core_listener: core_listener, nodes, registry, core, mainloop, end, answered })
    }

    /// Waits until PipeWire has answered everything asked so far, for `limit` at most.
    fn answered(&self, limit: Duration) -> Result<(), String> {
        let asked = self.core.sync(0).map_err(|e| format!("PipeWire: {e}"))?.seq();
        let deadline = Instant::now() + limit;
        let timer = self.mainloop.loop_().add_timer({
            let mainloop = self.mainloop.clone();
            move |_| mainloop.quit()
        });
        timer.update_timer(Some(limit), Some(LOOK)).into_result().map_err(|e| format!("PipeWire timer: {e}"))?;
        while !answered_at_least(self.answered.get(), asked) {
            self.end.check()?;
            if Instant::now() >= deadline {
                return Err("PipeWire does not answer".into());
            }
            self.mainloop.run();
        }
        self.end.check()
    }

    /// How the video source `global` can give its pictures.
    fn modes(&self, global: &pw::registry::GlobalObject<pw::properties::PropertiesBox>) -> Result<Vec<Mode>, String> {
        let bound: pw::node::Node = self.registry.bind(global).map_err(|e| format!("the camera cannot be asked: {e}"))?;
        let found = Rc::new(RefCell::new(Vec::new()));
        let _listener = bound
            .add_listener_local()
            .param({
                let found = found.clone();
                move |_, kind, _, _, pod| {
                    if let Some(pod) = pod.filter(|_| kind == ParamType::EnumFormat) {
                        found.borrow_mut().extend(modes(pod));
                    }
                }
            })
            .register();
        bound.enum_params(0, Some(ParamType::EnumFormat), 0, u32::MAX);
        self.answered(ANSWER)?;
        Ok(found.take())
    }
}

type Answer = Result<(Format, pw::channel::Sender<Stop>), String>;

/// The camera's thread. Says on `opened` how the opening went; after that, how the camera ended if it
/// ended by itself.
fn run(id: &str, way: Way, slot: &Arc<Slot>, events: Rc<dyn Fn(CameraEvent)>, opened: &mpsc::Sender<Answer>) {
    let over = match capture(id, way, slot, events.clone(), opened) {
        Ok(over) => over,
        Err(reason) => {
            // Without an answer yet it is the opening that failed; whoever opens hears it there.
            let _ = opened.send(Err(reason));
            return;
        }
    };
    if let Some(over) = over {
        let (Over::Gone(reason) | Over::Failed(reason)) = &over;
        tracing::info!(camera = id, reason, "a camera ended");
        let reason = reason.clone();
        slot.end(over);
        events(CameraEvent::Ended(reason));
    }
}

/// What the stream's callbacks know, on its thread.
struct Local {
    colour: Colour,
    /// The buffers have the format agreed on.
    agreed: bool,
    streamed: bool,
    last: Option<Instant>,
    clock: CaptureClock,
}

/// Opens the camera and runs it until it ends, which is the answer, or is closed, which is none.
fn capture(id: &str, way: Way, slot: &Arc<Slot>, events: Rc<dyn Fn(CameraEvent)>, opened: &mpsc::Sender<Answer>) -> Result<Option<Over>, String> {
    let connection = Connection::open(way)?;
    connection.answered(ANSWER)?;
    let (global, serial) = {
        let mut nodes = connection.nodes.borrow_mut();
        let at = nodes.iter().position(|node| node.info.id == id).ok_or("this camera is not there")?;
        let global = nodes.swap_remove(at).global;
        let serial = global.props.as_ref().and_then(|props| props.get(*pw::keys::OBJECT_SERIAL)).map(str::to_owned);
        (global, serial)
    };
    let end = connection.end.clone();
    let gone = connection
        .registry
        .add_listener_local()
        .global_remove({
            let (end, camera) = (end.clone(), global.id);
            move |id| {
                if id == camera {
                    end.say(Over::Gone("the camera was disconnected".into()));
                }
            }
        })
        .register();
    let modes = connection.modes(&global)?;
    let mode = choose(&modes).ok_or_else(|| format!("the camera gives no picture that can be used (none of its {} modes is within {WIDTH}x{HEIGHT} at {LEAST_FPS} a second or more in YUY2, NV12, I420 or MJPG)", modes.len()))?;
    tracing::info!(camera = id, format = mode.format.name(), width = mode.size.width, height = mode.size.height, fps = mode.fps, of = modes.len(), "opening a camera");

    let mut properties = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Camera",
        *pw::keys::NODE_NAME => "pylon-camera",
        // This camera or none: never another one in its place.
        *pw::keys::NODE_DONT_RECONNECT => "true",
        "node.dont-fallback" => "true",
    };
    // By its serial, which no later node gets; its id can be given again.
    properties.insert(*pw::keys::TARGET_OBJECT, serial.unwrap_or_else(|| global.id.to_string()));
    let stream = pw::stream::StreamRc::new(connection.core.clone(), "pylon-camera", properties).map_err(|e| format!("PipeWire stream: {e}"))?;
    let local = Rc::new(RefCell::new(Local { colour: Colour::UNSTATED, agreed: false, streamed: false, last: None, clock: CaptureClock::default() }));

    let stream_listener = stream
        .add_local_listener_with_user_data(())
        .state_changed({
            let (local, end) = (local.clone(), end.clone());
            move |_, _, old, new| {
                tracing::debug!(?old, ?new, "camera stream");
                let streamed = local.borrow().streamed;
                match new {
                    pw::stream::StreamState::Streaming => local.borrow_mut().streamed = true,
                    pw::stream::StreamState::Error(message) if !streamed => end.say(Over::Failed(format!("the camera cannot be opened: {message}"))),
                    _ if streamed => end.say(Over::Gone("the camera was disconnected".into())),
                    _ => {}
                }
            }
        })
        .param_changed({
            let local = local.clone();
            move |stream, _, id, pod| {
                let Some(pod) = pod.filter(|_| id == ParamType::Format.as_raw()) else { return };
                let mut local = local.borrow_mut();
                local.agreed = true;
                local.colour = read(pod).map_or(Colour::UNSTATED, |format| colour(&format));
                drop(local);
                let asked = buffers().and_then(|bytes| {
                    let [buffers, header] = bytes.each_ref().map(|bytes| Pod::from_bytes(bytes).ok_or("pod"));
                    stream.update_params(&mut [buffers?, header?]).map_err(|e| e.to_string())
                });
                if let Err(reason) = asked {
                    tracing::warn!(reason, "the camera's buffers");
                }
            }
        })
        .process({
            let (local, slot) = (local.clone(), slot.clone());
            move |stream, _| {
                let first = {
                    let mut local = local.borrow_mut();
                    let first = local.last.is_none();
                    take_newest(stream, &mode, &mut local, &slot);
                    first && local.last.is_some()
                };
                if first {
                    let Mode { format, size, fps, .. } = mode;
                    events(CameraEvent::Ready { width: size.width & !1, height: size.height & !1, fps, format: format.name() });
                }
            }
        })
        .register()
        .map_err(|e| format!("PipeWire stream: {e}"))?;

    let (stop, stopped) = pw::channel::channel::<Stop>();
    let closed = Rc::new(Cell::new(false));
    let _stopped = stopped.attach(connection.mainloop.loop_(), {
        let (closed, mainloop) = (closed.clone(), connection.mainloop.clone());
        move |Stop| {
            closed.set(true);
            mainloop.quit();
        }
    });
    let began = Instant::now();
    let watch = connection.mainloop.loop_().add_timer({
        let (local, slot, end) = (local.clone(), slot.clone(), end.clone());
        move |_| {
            let last = local.borrow().last;
            if let Some(reason) = failure(began, last, slot.lock().unreadable.as_ref(), Instant::now()) {
                end.say(Over::Failed(reason));
            }
        }
    });
    watch.update_timer(Some(LOOK), Some(LOOK)).into_result().map_err(|e| format!("PipeWire timer: {e}"))?;

    let offer = offer(&mode)?;
    let flags = pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS;
    stream
        .connect(spa::utils::Direction::Input, None, flags, &mut [Pod::from_bytes(&offer).ok_or("pod")?])
        .map_err(|e| format!("the camera cannot be opened: {e}"))?;
    if opened.send(Ok((mode.format, stop))).is_ok() {
        while !closed.get() && !end.is_said() {
            connection.mainloop.run();
        }
    }

    let ended = end.over.take();
    let is_lost = ended == Some(Over::Failed(LOST.into()));
    // What follows is our own doing, and no news of the camera.
    drop((watch, stream_listener, gone));
    let _ = stream.disconnect();
    // Until PipeWire has taken the stream away the camera is still in use.
    if !is_lost && let Err(reason) = connection.answered(LAST_ANSWER) {
        tracing::warn!(camera = id, reason, "a camera was closed without PipeWire's answer");
    }
    Ok(ended.filter(|_| !closed.get()))
}

/// Gives every buffer that came back, the newest one's picture put into the slot first.
fn take_newest(stream: &pw::stream::Stream, mode: &Mode, local: &mut Local, slot: &Slot) {
    let mut newest: Option<*mut pw::sys::pw_buffer> = None;
    loop {
        // SAFETY: buffers are dequeued and queued on the stream's thread only.
        let buffer = unsafe { stream.dequeue_raw_buffer() };
        if buffer.is_null() {
            break;
        }
        // SAFETY: just dequeued.
        let older = if unsafe { holds_picture(buffer) } { newest.replace(buffer) } else { Some(buffer) };
        if let Some(older) = older {
            // SAFETY: dequeued above and not queued since.
            unsafe { stream.queue_raw_buffer(older) };
        }
    }
    let Some(buffer) = newest else { return };
    if local.agreed {
        let arrived = Instant::now();
        // SAFETY: dequeued above and not queued since; the stream is alive.
        let (header, now) = unsafe { (header(buffer), pw::sys::pw_stream_get_nsec(stream.as_raw_ptr())) };
        let at = local.clock.stamp(arrived, header.and_then(|header| taken_at(arrived, header.pts, now)));
        local.last = Some(arrived);
        slot.put(|picture| {
            (picture.size, picture.format, picture.colour, picture.at) = (mode.size, mode.format, local.colour, at);
            // SAFETY: as above, and it holds a picture.
            unsafe { copy(buffer, picture) };
        });
    }
    // SAFETY: dequeued above and not queued since.
    unsafe { stream.queue_raw_buffer(buffer) };
}

/// When a picture was taken whose header says `pts`, on the clock that shows `now` (both in
/// nanoseconds) at `arrived`. None for a header without a time.
fn taken_at(arrived: Instant, pts: i64, now: u64) -> Option<Instant> {
    let pts = u64::try_from(pts).ok().filter(|pts| *pts > 0)?;
    let span = Duration::from_nanos(now.abs_diff(pts));
    if pts <= now { arrived.checked_sub(span) } else { arrived.checked_add(span) }
}

/// The blocks of memory of `buffer`.
///
/// # Safety
/// `buffer` is dequeued from a stream and not queued again while the blocks are used.
unsafe fn blocks<'a>(buffer: *mut pw::sys::pw_buffer) -> &'a [spa_sys::spa_data] {
    // SAFETY: a dequeued buffer points to its spa_buffer, which has `n_datas` blocks.
    unsafe {
        let spa = (*buffer).buffer;
        if spa.is_null() || (*spa).datas.is_null() { &[] } else { std::slice::from_raw_parts((*spa).datas, (*spa).n_datas as usize) }
    }
}

/// The header of `buffer`.
///
/// # Safety
/// As for `blocks`.
unsafe fn header(buffer: *mut pw::sys::pw_buffer) -> Option<spa_sys::spa_meta_header> {
    // SAFETY: a dequeued buffer points to its spa_buffer, which has `n_metas` metas, each as long as
    // it says.
    unsafe {
        let spa = (*buffer).buffer;
        if spa.is_null() || (*spa).metas.is_null() {
            return None;
        }
        let metas = std::slice::from_raw_parts((*spa).metas, (*spa).n_metas as usize);
        let meta = metas.iter().find(|meta| meta.type_ == spa_sys::SPA_META_Header && !meta.data.is_null() && meta.size as usize >= size_of::<spa_sys::spa_meta_header>())?;
        Some(meta.data.cast::<spa_sys::spa_meta_header>().read_unaligned())
    }
}

/// Whether there is a picture in `buffer`, in memory and not marked as broken by the camera.
///
/// # Safety
/// As for `blocks`.
unsafe fn holds_picture(buffer: *mut pw::sys::pw_buffer) -> bool {
    // SAFETY: the caller's.
    let (blocks, header) = unsafe { (blocks(buffer), header(buffer)) };
    let is_whole = |block: &spa_sys::spa_data| {
        // SAFETY: a chunk that is not null is the block's.
        !block.data.is_null() && block.maxsize > 0 && unsafe { block.chunk.as_ref() }.is_some_and(|chunk| chunk.size > 0 && chunk.flags & spa_sys::SPA_CHUNK_FLAG_CORRUPTED as i32 == 0)
    };
    !blocks.is_empty() && blocks.iter().all(is_whole) && header.is_none_or(|header| header.flags & spa_sys::SPA_META_HEADER_FLAG_CORRUPTED == 0)
}

/// Copies the bytes of `buffer` into `picture`.
///
/// # Safety
/// As for `blocks`, and `holds_picture`.
unsafe fn copy(buffer: *mut pw::sys::pw_buffer, picture: &mut Picture) {
    picture.bytes.clear();
    picture.blocks.clear();
    // SAFETY: the caller's.
    for block in unsafe { blocks(buffer) } {
        // SAFETY: a block that holds a picture has a chunk, and `maxsize` mapped bytes.
        let (bytes, stride) = unsafe {
            let chunk = &*block.chunk;
            let offset = chunk.offset % block.maxsize;
            let length = chunk.size.min(block.maxsize - offset) as usize;
            (std::slice::from_raw_parts(block.data.cast::<u8>().add(offset as usize), length), chunk.stride.max(0) as usize)
        };
        picture.blocks.push((picture.bytes.len(), stride));
        picture.bytes.extend_from_slice(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (u32, u32) = (1280, 720);
    const VGA: (u32, u32) = (640, 480);

    fn rectangle((width, height): (u32, u32)) -> Rectangle {
        Rectangle { width, height }
    }

    fn per_second(num: u32) -> Fraction {
        Fraction { num, denom: 1 }
    }

    fn one_of(rates: &[Fraction]) -> Value {
        Value::Choice(ChoiceValue::Fraction(Choice(ChoiceFlags::empty(), ChoiceEnum::Enum { default: rates[0], alternatives: rates.to_vec() })))
    }

    fn range<T: spa::pod::CanonicalFixedSizedPod>(default: T, min: T, max: T) -> Choice<T> {
        Choice(ChoiceFlags::empty(), ChoiceEnum::Range { default, min, max })
    }

    /// A format as PipeWire lists it for a camera.
    fn listed(subtype: MediaSubtype, format: Option<VideoFormat>, more: Vec<(u32, Value)>) -> Vec<u8> {
        let mut properties = vec![
            stated(spa_sys::SPA_FORMAT_mediaType, Value::Id(Id(MediaType::Video.as_raw()))),
            stated(spa_sys::SPA_FORMAT_mediaSubtype, Value::Id(Id(subtype.as_raw()))),
        ];
        properties.extend(format.map(|format| stated(spa_sys::SPA_FORMAT_VIDEO_format, Value::Id(Id(format.as_raw())))));
        properties.extend(more.into_iter().map(|(key, value)| stated(key, value)));
        serialize(Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties }).unwrap()
    }

    fn sized(size: (u32, u32), rates: &[u32]) -> Vec<(u32, Value)> {
        let rates: Vec<Fraction> = rates.iter().map(|rate| per_second(*rate)).collect();
        vec![(spa_sys::SPA_FORMAT_VIDEO_size, Value::Rectangle(rectangle(size))), (spa_sys::SPA_FORMAT_VIDEO_framerate, one_of(&rates))]
    }

    fn raw(format: VideoFormat, size: (u32, u32), rates: &[u32]) -> Vec<u8> {
        listed(MediaSubtype::Raw, Some(format), sized(size, rates))
    }

    fn mjpg(size: (u32, u32), rates: &[u32]) -> Vec<u8> {
        listed(MediaSubtype::Mjpg, None, sized(size, rates))
    }

    fn all_modes(pods: &[Vec<u8>]) -> Vec<Mode> {
        pods.iter().flat_map(|pod| modes(Pod::from_bytes(pod).unwrap())).collect()
    }

    fn chosen(pods: &[Vec<u8>]) -> Option<(Format, (u32, u32), u32)> {
        choose(&all_modes(pods)).map(|mode| (mode.format, (mode.size.width, mode.size.height), mode.fps))
    }

    #[test]
    fn a_camera_is_opened_at_720p_and_30_uncompressed_if_it_can_else_as_mjpg() {
        const YUY2: VideoFormat = VideoFormat::YUY2;
        const NV12: VideoFormat = VideoFormat::NV12;
        // As a webcam on USB 2 has it: uncompressed only small or slow.
        let usual = [raw(YUY2, VGA, &[30, 15]), raw(YUY2, HD, &[10, 5]), mjpg((1920, 1080), &[30]), mjpg(HD, &[60, 30, 15]), mjpg(VGA, &[30])];
        assert_eq!(chosen(&usual), Some((Format::Mjpg, HD, 30)));
        let fast = [mjpg(HD, &[30]), raw(YUY2, HD, &[60, 30]), raw(NV12, HD, &[30])];
        assert_eq!(chosen(&fast), Some((Format::Yuy2, HD, 30)));
        assert_eq!(chosen(&fast[..1]), Some((Format::Mjpg, HD, 30)));
        assert_eq!(chosen(&[raw(NV12, HD, &[60, 50]), mjpg(HD, &[30])]), Some((Format::Nv12, HD, 50)));
    }

    #[test]
    fn a_camera_without_720p_at_30_is_opened_at_its_largest_size_within_it_at_15_or_more() {
        const I420: VideoFormat = VideoFormat::I420;
        assert_eq!(chosen(&[raw(I420, (320, 240), &[30]), raw(I420, VGA, &[30]), raw(I420, (1920, 1080), &[30])]), Some((Format::I420, VGA, 30)));
        // Size before rate, down to 15 and no slower.
        assert_eq!(chosen(&[raw(I420, HD, &[20, 15]), mjpg(VGA, &[30])]), Some((Format::I420, HD, 20)));
        assert_eq!(chosen(&[raw(I420, HD, &[14, 5]), mjpg(VGA, &[30])]), Some((Format::Mjpg, VGA, 30)));
        // As tall as wide: neither side over its limit.
        assert_eq!(chosen(&[raw(I420, (1000, 1000), &[30]), raw(I420, (720, 720), &[30])]), Some((Format::I420, (720, 720), 30)));
        assert_eq!(chosen(&[raw(I420, (1920, 1080), &[30]), raw(I420, HD, &[10])]), None);
        assert_eq!(chosen(&[]), None);
    }

    #[test]
    fn a_range_of_sizes_and_rates_is_taken_at_720p_and_30_or_as_near_as_it_goes() {
        let ranged = |min: (u32, u32), max: (u32, u32), least: u32, most: u32| {
            let size = Value::Choice(ChoiceValue::Rectangle(range(rectangle(min), rectangle(min), rectangle(max))));
            let rate = Value::Choice(ChoiceValue::Fraction(range(per_second(least), per_second(least), per_second(most))));
            [listed(MediaSubtype::Raw, Some(VideoFormat::NV12), vec![(spa_sys::SPA_FORMAT_VIDEO_size, size), (spa_sys::SPA_FORMAT_VIDEO_framerate, rate)])]
        };
        assert_eq!(chosen(&ranged((16, 16), (4096, 4096), 1, 120)), Some((Format::Nv12, HD, 30)));
        assert_eq!(chosen(&ranged((16, 16), (800, 600), 1, 25)), Some((Format::Nv12, (800, 600), 25)));
        assert_eq!(chosen(&ranged((16, 16), (4096, 4096), 50, 120)), Some((Format::Nv12, HD, 50)));
        assert_eq!(chosen(&ranged((1920, 1080), (4096, 4096), 1, 120)), None);
        assert_eq!((within(1280, 100, 2000, 100), within(1280, 100, 2000, 0), within(5, 7, 3, 2)), (1200, 1280, 7));
    }

    #[test]
    fn stepped_framerate_range_stays_on_the_cameras_step_grid() {
        let stepped = |min: Fraction, max: Fraction, step: Fraction| {
            let size = Value::Rectangle(rectangle(HD));
            let rate = Value::Choice(ChoiceValue::Fraction(Choice(ChoiceFlags::empty(), ChoiceEnum::Step { default: min, min, max, step })));
            let pod = listed(MediaSubtype::Raw, Some(VideoFormat::NV12), vec![(spa_sys::SPA_FORMAT_VIDEO_size, size), (spa_sys::SPA_FORMAT_VIDEO_framerate, rate)]);
            let mode = choose(&all_modes(&[pod])).unwrap();
            (mode.rate.unwrap(), mode.fps)
        };
        assert_eq!(stepped(per_second(5), per_second(50), per_second(10)), (per_second(25), 25));
        assert_eq!(stepped(per_second(10), per_second(60), per_second(10)), (per_second(30), 30));
        assert_eq!(stepped(per_second(0), per_second(60), per_second(12)), (per_second(24), 24));
        assert_eq!(stepped(per_second(5), per_second(20), per_second(10)), (per_second(15), 15));
    }

    #[test]
    fn a_rate_is_told_to_the_nearest_whole_and_asked_for_as_the_camera_states_it() {
        let ntsc = Fraction { num: 30000, denom: 1001 };
        let size = || (spa_sys::SPA_FORMAT_VIDEO_size, Value::Rectangle(rectangle(HD)));
        let mode = |more: Vec<(u32, Value)>| choose(&all_modes(&[listed(MediaSubtype::Mjpg, None, more)])).unwrap();
        let exact = mode(vec![size(), (spa_sys::SPA_FORMAT_VIDEO_framerate, one_of(&[ntsc]))]);
        assert_eq!((exact.rate, exact.fps), (Some(ntsc), 30));
        assert_eq!((mode(vec![size()]).rate, mode(vec![size()]).fps), (None, 30));
        // Offered, it is that mode and no other.
        for mode in [exact, mode(vec![size()]), Mode { format: Format::Nv12, ..exact }] {
            assert_eq!(all_modes(&[offer(&mode).unwrap()]), [mode]);
        }
    }

    #[test]
    fn formats_that_cannot_be_read_and_pictures_on_the_gpu_are_no_modes() {
        let mut on_the_gpu = sized(HD, &[30]);
        on_the_gpu.push((spa_sys::SPA_FORMAT_VIDEO_modifier, Value::Long(0)));
        let none = [
            raw(VideoFormat::GRAY8, HD, &[30]),
            listed(MediaSubtype::H264, None, sized(HD, &[30])),
            listed(MediaSubtype::Raw, Some(VideoFormat::NV12), on_the_gpu),
            buffers().unwrap()[0].clone(),
        ];
        assert_eq!(all_modes(&none), []);
        assert!(!usable_camera_modes(&all_modes(&none)));
        assert!(usable_camera_modes(&all_modes(&[mjpg(HD, &[30])])));
    }

    /// As a plain number it would have to be the very kinds the camera has: one with a single kind of
    /// memory would not open.
    #[test]
    fn either_kind_of_memory_will_do_for_the_buffers() {
        let asked = buffers().unwrap();
        let object = read(Pod::from_bytes(&asked[0]).unwrap()).unwrap();
        let kinds = property(&object, spa_sys::SPA_PARAM_BUFFERS_dataType);
        let Some(Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Flags { default, .. })))) = kinds else { panic!("{kinds:?}") };
        assert_eq!(*default, (1 << spa_sys::SPA_DATA_MemFd) | (1 << spa_sys::SPA_DATA_MemPtr));
    }

    #[test]
    fn samples_are_in_the_colours_the_format_states_and_in_bt_601_and_limited_range_without() {
        let stated = |matrix: Option<u32>, range: Option<u32>| {
            let of = |key: u32, id: Option<u32>| id.map(|id| (key, Value::Id(Id(id))));
            let more = of(spa_sys::SPA_FORMAT_VIDEO_colorMatrix, matrix).into_iter().chain(of(spa_sys::SPA_FORMAT_VIDEO_colorRange, range)).collect();
            colour(&read(Pod::from_bytes(&listed(MediaSubtype::Raw, Some(VideoFormat::YUY2), more)).unwrap()).unwrap())
        };
        assert_eq!(stated(None, None), Colour::UNSTATED);
        assert_eq!(stated(Some(spa_sys::SPA_VIDEO_COLOR_MATRIX_UNKNOWN), Some(spa_sys::SPA_VIDEO_COLOR_RANGE_UNKNOWN)), Colour::UNSTATED);
        assert_eq!(stated(Some(spa_sys::SPA_VIDEO_COLOR_MATRIX_BT601), Some(spa_sys::SPA_VIDEO_COLOR_RANGE_0_255)), Colour { full_range: true, ..Colour::UNSTATED });
        assert_eq!(stated(Some(spa_sys::SPA_VIDEO_COLOR_MATRIX_BT709), Some(spa_sys::SPA_VIDEO_COLOR_RANGE_16_235)), Colour { matrix: Matrix::Bt709, full_range: false });
    }

    /// Already in the colours that are sent, so that a sample comes out as it went in.
    const SENT: Colour = Colour { matrix: Matrix::Bt709, full_range: false };

    /// A 4x2 picture of luma 50, U 100 and V 150, with 9 between the lines where `gap` says so.
    fn small(format: Format, gap: usize, in_one_block: bool) -> Picture {
        let lines = |pattern: &[u8], count: usize, gap: usize| [pattern, &vec![9; gap]].concat().repeat(count);
        let planes = match format {
            Format::Yuy2 => vec![(lines(&[50, 100, 50, 150, 50, 100, 50, 150], 2, gap), 8 + gap)],
            Format::Nv12 => vec![(lines(&[50; 4], 2, gap), 4 + gap), (lines(&[100, 150, 100, 150], 1, gap), 4 + gap)],
            _ => vec![(lines(&[50; 4], 2, gap), 4 + gap), (lines(&[100; 2], 1, gap / 2), 2 + gap / 2), (lines(&[150; 2], 1, gap / 2), 2 + gap / 2)],
        };
        let mut picture = Picture { size: Rectangle { width: 4, height: 2 }, format, colour: SENT, ..Picture::default() };
        for (bytes, stride) in planes {
            if picture.blocks.is_empty() || !in_one_block {
                // A camera that leaves no gap need not say how far its lines are apart.
                picture.blocks.push((picture.bytes.len(), if gap == 0 { 0 } else { stride }));
            }
            picture.bytes.extend(bytes);
        }
        picture
    }

    fn samples(frame: &I420Frame) -> Vec<Vec<u8>> {
        frame.picture.planes().iter().map(|plane| (0..plane.height).flat_map(|y| plane.line(y)[..plane.width].to_vec()).collect()).collect()
    }

    #[test]
    fn planes_are_found_in_one_block_or_several_with_and_without_gaps_between_lines() {
        for format in [Format::Yuy2, Format::Nv12, Format::I420] {
            for (gap, in_one_block) in [(0, true), (0, false), (4, true), (4, false)] {
                let mut picture = small(format, gap, in_one_block);
                let mut decoder = Decoder::Raw(FrameMaker::new());
                assert_eq!(samples(&decoder.frame(&picture).unwrap()), [vec![50; 8], vec![100; 2], vec![150; 2]], "{format:?} {gap} {in_one_block}");
                picture.bytes.truncate(picture.bytes.len() - gap - 1);
                assert!(decoder.frame(&picture).is_err(), "{format:?} {gap} {in_one_block}");
            }
        }
        assert!(Decoder::Raw(FrameMaker::new()).frame(&Picture::default()).is_err());
    }

    fn reader() -> (Arc<Slot>, Reader) {
        let slot = Arc::new(Slot::default());
        (slot.clone(), Reader { slot, taken: Picture::default(), decoder: Decoder::Raw(FrameMaker::new()) })
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn luma(produced: Result<Produced<I420Frame>, Error>) -> u8 {
        match produced {
            Ok(Produced::Frame(frame)) => samples(&frame)[0][0],
            other => panic!("{other:?}"),
        }
    }

    fn grey(luma: u8) -> Picture {
        let mut picture = small(Format::I420, 0, true);
        picture.bytes[..8].fill(luma);
        picture
    }

    #[test]
    fn a_reader_gets_the_newest_picture_once_and_waits_no_longer_than_it_may() {
        let (slot, mut reader) = reader();
        assert!(matches!(reader.next(Instant::now()), Ok(Produced::Idle)));
        slot.put(|picture| *picture = grey(60));
        slot.put(|picture| *picture = grey(70));
        assert_eq!(luma(reader.next(soon())), 70);
        let until = Instant::now() + Duration::from_millis(20);
        assert!(matches!(reader.next(until), Ok(Produced::Idle)));
        assert!(Instant::now() >= until);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| luma(reader.next(soon())));
            slot.put(|picture| *picture = grey(80));
            assert_eq!(waiting.join().unwrap(), 80);
        });
    }

    #[test]
    fn a_reader_hears_that_the_camera_went_or_failed_even_with_a_picture_left() {
        let (slot, mut gone) = reader();
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| gone.next(soon()));
            slot.end(Over::Gone("unplugged".into()));
            assert!(matches!(waiting.join().unwrap(), Ok(Produced::End)));
        });
        let (slot, mut failed) = reader();
        slot.put(|picture| *picture = grey(60));
        slot.end(Over::Failed("broken".into()));
        slot.end(Over::Gone("later".into()));
        assert!(matches!(failed.next(soon()), Err(error) if error.to_string() == "broken"));
    }

    #[test]
    fn a_picture_that_cannot_be_read_is_passed_over_and_remembered_until_one_can() {
        let (slot, mut reader) = reader();
        let mut firsts = Vec::new();
        for _ in 0..2 {
            slot.put(|picture| *picture = Picture::default());
            assert!(matches!(reader.next(Instant::now()), Ok(Produced::Idle)));
            let run = slot.lock().unreadable.clone().unwrap();
            assert!(run.last >= run.first);
            firsts.push(run.first);
        }
        assert_eq!(firsts[0], firsts[1]);
        slot.put(|picture| *picture = grey(60));
        assert_eq!(luma(reader.next(soon())), 60);
        assert!(slot.lock().unreadable.is_none());
    }

    #[test]
    fn a_camera_that_gives_nothing_or_nothing_readable_has_failed_after_its_time() {
        let opened = Instant::now();
        let at = |ms: u64| opened + Duration::from_millis(ms);
        let failed = |last: Option<u64>, run: Option<(u64, u64)>, now: u64| {
            let run = run.map(|(first, last)| Unreadable { first: at(first), last: at(last), reason: "not a JPEG".into() });
            failure(opened, last.map(at), run.as_ref(), at(now))
        };
        assert_eq!(failed(None, None, 7_999), None);
        assert_eq!(failed(None, None, 8_000).as_deref(), Some("the camera gave no picture within 8 s"));
        assert_eq!(failed(Some(9_000), None, 13_999), None);
        assert_eq!(failed(Some(9_000), None, 14_000).as_deref(), Some("the camera has given no picture for 5 s"));
        assert_eq!(failed(Some(9_000), Some((1_000, 6_000)), 9_100).as_deref(), Some("the camera's pictures cannot be read: not a JPEG"));
        // One broken picture, and nobody who reads since.
        assert_eq!(failed(Some(9_000), Some((1_000, 1_000)), 9_100), None);
    }

    #[test]
    fn what_says_it_is_a_camera_comes_before_other_video_sources() {
        let info = |id: &str| CameraInfo { id: id.into(), name: String::new() };
        let ordered = in_order(vec![(info("screen"), false), (info("first"), true), (info("other"), false), (info("second"), true)]);
        assert_eq!(ordered.iter().map(|info| info.id.as_str()).collect::<Vec<_>>(), ["first", "second", "screen", "other"]);
    }

    #[test]
    fn a_picture_was_taken_when_its_header_says() {
        let arrived = Instant::now() + Duration::from_secs(10);
        let ms = Duration::from_millis(1);
        assert_eq!(taken_at(arrived, 7_000_000, 10_000_000), Some(arrived - 3 * ms));
        assert_eq!(taken_at(arrived, 12_000_000, 10_000_000), Some(arrived + 2 * ms));
        assert_eq!([0, -1].map(|pts| taken_at(arrived, pts, 10_000_000)), [None, None]);
    }

    #[test]
    fn a_buffer_is_copied_from_its_offset_and_one_marked_broken_or_empty_is_not_a_picture() {
        let mut bytes: Vec<u8> = (0..16).collect();
        // SAFETY: plain C data, for which all zeros is valid.
        let (mut data, mut meta_header, mut buffer): (spa_sys::spa_data, spa_sys::spa_meta_header, pw::sys::pw_buffer) = unsafe { (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed()) };
        let mut chunk = spa_sys::spa_chunk { offset: 4, size: 8, stride: 4, flags: 0 };
        (data.type_, data.data, data.maxsize) = (spa_sys::SPA_DATA_MemPtr, bytes.as_mut_ptr().cast(), 16);
        meta_header.pts = 77;
        let mut meta = spa_sys::spa_meta { type_: spa_sys::SPA_META_Header, size: size_of::<spa_sys::spa_meta_header>() as u32, data: (&raw mut meta_header).cast() };
        let (chunk, meta_header) = (&raw mut chunk, &raw mut meta_header);
        data.chunk = chunk;
        let mut spa = spa_sys::spa_buffer { n_metas: 1, n_datas: 1, metas: &raw mut meta, datas: &raw mut data };
        let spa = &raw mut spa;
        buffer.buffer = spa;
        let buffer = &raw mut buffer;
        // SAFETY: every pointer is to a local that outlives this, and nothing else uses them meanwhile.
        unsafe {
            assert!(holds_picture(buffer));
            assert_eq!(header(buffer).map(|header| header.pts), Some(77));
            let mut picture = Picture::default();
            copy(buffer, &mut picture);
            assert_eq!((picture.bytes.as_slice(), picture.blocks.as_slice()), (&[4, 5, 6, 7, 8, 9, 10, 11][..], &[(0, 4)][..]));
            // More than there is: up to the end.
            (*chunk).size = 100;
            copy(buffer, &mut picture);
            assert_eq!(picture.bytes, (4..16).collect::<Vec<u8>>());

            (*meta_header).flags = spa_sys::SPA_META_HEADER_FLAG_CORRUPTED;
            assert!(!holds_picture(buffer));
            (*meta_header).flags = 0;
            (*chunk).flags = spa_sys::SPA_CHUNK_FLAG_CORRUPTED as i32;
            assert!(!holds_picture(buffer));
            ((*chunk).flags, (*chunk).size) = (0, 0);
            assert!(!holds_picture(buffer));
            (*spa).n_datas = 0;
            assert!(!holds_picture(buffer));
            ((*spa).metas, (*spa).datas) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert!(!holds_picture(buffer) && header(buffer).is_none());
        }
    }

    #[test]
    fn multi_block_plane_does_not_read_past_its_own_block() {
        // Two blocks: plane 0 only holds 4 bytes (too short for a 4x2 luma plane),
        // followed by plane 1 holding 8 bytes. Plane 0 must NOT read into plane 1.
        let picture = Picture {
            bytes: vec![50, 50, 50, 50, 100, 150, 100, 150, 1, 2, 3, 4],
            blocks: vec![(0, 4), (4, 4)],
            size: Rectangle { width: 4, height: 2 },
            format: Format::Nv12,
            colour: SENT,
            at: Instant::now(),
        };
        let y = picture.plane(0, 4, 2).unwrap();
        assert_eq!(y.bytes.len(), 4, "plane 0 must stop at blocks[1].0 and not bleed into plane 1");
    }

    #[test]
    fn coalesced_and_wrapped_core_done_sequences_satisfy_wait() {
        assert!(!answered_at_least(None, 10));
        assert!(answered_at_least(Some(10), 10));
        assert!(answered_at_least(Some(11), 10));
        assert!(!answered_at_least(Some(9), 10));
        assert!(answered_at_least(Some(i32::MIN), i32::MAX));
        assert!(!answered_at_least(Some(i32::MAX), i32::MIN));
    }
}
