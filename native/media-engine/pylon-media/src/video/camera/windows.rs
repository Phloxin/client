// Cameras on Windows, through Media Foundation.
//
// Listing reads what Windows keeps of its cameras and opens no device. An open camera has one thread.
// It asks Media Foundation for a picture and hears of it by a call back, so that it never waits there:
// a read that waits has no limit, and does not return even when the device is shut down under it. The
// thread copies each picture into a slot, where the newest wins, and notices a camera that gives
// nothing. Whoever reads the camera converts only the pictures it takes.
//
// Media Foundation decodes what the camera compresses (MJPG) and gives NV12, or else YUY2. Its
// libraries are loaded when they are first asked for, not with the program: the editions of Windows
// sold without media features lack them, and a program that names them would not start there.

use std::{
    ffi::c_void,
    marker::PhantomData,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicU32, Ordering, fence},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, E_NOINTERFACE, E_POINTER, S_OK},
        Media::MediaFoundation::{
            IMF2DBuffer, IMFActivate, IMFAttributes, IMFMediaBuffer, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader, IMFSourceReaderCallback,
            IMFSourceReaderCallback_Vtbl, IMFSourceReaderEx,
            MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_E_HW_MFT_FAILED_START_STREAMING, MF_E_NO_MORE_TYPES,
            MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED, MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
            MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SOURCE_READER_ALL_STREAMS,
            MF_SOURCE_READER_ASYNC_CALLBACK, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
            MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFMediaType_Video, MFNominalRange_0_255,
            MFSTARTUP_LITE, MFSampleExtension_DeviceTimestamp, MFVideoFormat_H264, MFVideoFormat_I420, MFVideoFormat_IYUV, MFVideoFormat_MJPG,
            MFVideoFormat_NV12, MFVideoFormat_YUY2, MFVideoTransferMatrix_BT709,
        },
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    },
    core::{GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PCSTR, PCWSTR, PWSTR, s, w},
};

use super::{Camera, CameraEvent, CameraInfo, Colour, FrameMaker, I420Frame, Matrix, Samples};
use crate::{
    Error,
    video::{Produced, software::picture::Plane, timing::CaptureClock},
};

/// The largest picture asked for, and the rate.
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const FPS: u32 = 30;
/// The slowest rate a camera is opened at.
const LEAST_FPS: u32 = 15;

/// A camera without its first picture after this has failed: some take seconds to start.
const FIRST_PICTURE: Duration = Duration::from_secs(8);
/// One that gave pictures and has given none, or none that can be read, for this long has failed.
const SILENCE: Duration = Duration::from_secs(5);
/// How often that is looked at.
const LOOK: Duration = Duration::from_millis(250);
/// Media Foundation gives up a picture that was asked for within this, or it is taken for hung.
const GIVEN_UP: Duration = Duration::from_secs(1);

const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn error(text: impl Into<String>) -> Error {
    Error::Media(text.into())
}

pub(super) fn list_cameras() -> Result<Vec<CameraInfo>, Error> {
    let media = MediaFoundation::start().map_err(error)?;
    media.cameras().map_err(|e| error(format!("Windows does not list its cameras: {e}")))
}

pub(super) fn open_camera(id: &str, events: impl Fn(CameraEvent) + Send + Sync + 'static) -> Result<Box<dyn Camera>, Error> {
    let slot = Arc::new(Slot::default());
    let (opened, answer) = mpsc::channel();
    let (tell, news) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("pylon-camera".into())
        .spawn({
            let (id, slot, tell) = (id.to_owned(), slot.clone(), tell.clone());
            move || run(&id, &slot, (tell, news), &events, &opened)
        })
        .map_err(|e| error(format!("no thread for the camera: {e}")))?;
    let open = Open { tell, thread: Some(thread) };
    // Answered, or the thread panicked and dropped its end.
    answer.recv().map_err(|_| error("opening the camera panicked"))?.map_err(error)?;
    Ok(Box::new(WindowsCamera { reader: Reader { slot, taken: Picture::default(), maker: FrameMaker::new() }, _open: open }))
}

/// An open camera: what its thread puts into the slot. Its thread ends with it, after the reader.
struct WindowsCamera {
    reader: Reader,
    _open: Open,
}

impl Camera for WindowsCamera {
    fn next(&mut self, until: Instant) -> Result<Produced<I420Frame>, Error> {
        self.reader.next(until)
    }
}

/// The camera's thread. Dropping this ends it, and with it the use of the device.
struct Open {
    tell: Sender<News>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Open {
    fn drop(&mut self) {
        // It cannot be told only when it has ended.
        let _ = self.tell.send(News::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// What a camera gives, and which of it is asked for.

/// The formats a camera has its pictures in, before Media Foundation makes `Output` of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Yuy2,
    Nv12,
    I420,
    Mjpg,
    H264,
    /// One that Media Foundation may know.
    Other,
}

impl Format {
    fn of(subtype: GUID) -> Format {
        match subtype {
            f if f == MFVideoFormat_YUY2 => Format::Yuy2,
            f if f == MFVideoFormat_NV12 => Format::Nv12,
            f if f == MFVideoFormat_I420 || f == MFVideoFormat_IYUV => Format::I420,
            f if f == MFVideoFormat_MJPG => Format::Mjpg,
            f if f == MFVideoFormat_H264 => Format::H264,
            _ => Format::Other,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Format::Yuy2 => "YUY2",
            Format::Nv12 => "NV12",
            Format::I420 => "I420",
            Format::Mjpg => "MJPG",
            Format::H264 => "H264",
            Format::Other => "another format",
        }
    }

    /// What is taken first of the same size and rate: what is not compressed.
    fn rank(self) -> u32 {
        match self {
            Format::Yuy2 | Format::Nv12 | Format::I420 => 0,
            Format::Mjpg => 1,
            Format::H264 => 2,
            Format::Other => 3,
        }
    }
}

/// One way a camera can give its pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mode {
    format: Format,
    width: u32,
    height: u32,
    /// To the nearest whole; a camera that states no rate is taken for one of `FPS`.
    fps: u32,
}

/// The modes that will do, by their place in `modes`, the best first: 1280x720 at 30 or more, not
/// compressed before MJPG; then the largest picture within that size at 15 or more. Of the same size
/// the rate nearest to 30 comes first, a higher one before a lower one. When a mode does not fit
/// within 1280x720 (such as 1080p-only capture dongles or portrait phone cameras), it follows as a
/// fallback ordered smallest area first.
fn in_order(modes: &[Mode]) -> Vec<usize> {
    let valid = |mode: &Mode| mode.width >= 2 && mode.height >= 2 && mode.fps >= LEAST_FPS;
    let fits = |mode: &Mode| mode.width <= WIDTH && mode.height <= HEIGHT;
    let mut fitting: Vec<usize> = (0..modes.len()).filter(|&at| valid(&modes[at])).collect();
    // Equals stay in the camera's own order.
    fitting.sort_by_key(|&at| {
        let mode = modes[at];
        let area = u64::from(mode.width) * u64::from(mode.height);
        if fits(&mode) {
            (0u8, std::cmp::Reverse(area), area, FPS.saturating_sub(mode.fps), mode.format.rank(), mode.fps)
        } else {
            (1u8, std::cmp::Reverse(0), area, FPS.saturating_sub(mode.fps), mode.format.rank(), mode.fps)
        }
    });
    fitting
}

/// Two numbers that Media Foundation keeps in one: a width and a height, or a rate's two parts.
fn pair(both: u64) -> (u32, u32) {
    ((both >> 32) as u32, both as u32)
}

/// To the nearest whole: 30000/1001 is 30. `FPS` for a rate that is not stated.
fn whole_rate((num, denom): (u32, u32)) -> u32 {
    if num == 0 || denom == 0 { FPS } else { (f64::from(num) / f64::from(denom)).round() as u32 }
}

/// What Media Foundation is asked to give.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Output {
    #[default]
    Nv12,
    Yuy2,
}

impl Output {
    fn subtype(self) -> GUID {
        match self {
            Output::Nv12 => MFVideoFormat_NV12,
            Output::Yuy2 => MFVideoFormat_YUY2,
        }
    }

    /// The bytes of one line of `width` pixels.
    fn line(self, width: usize) -> usize {
        match self {
            Output::Nv12 => width.next_multiple_of(2),
            Output::Yuy2 => 2 * width,
        }
    }
}

/// How the pictures lie in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    output: Output,
    width: usize,
    height: usize,
    /// Bytes from one line to the next, where the memory does not say it itself.
    stride: usize,
    colour: Colour,
}

impl Default for Layout {
    fn default() -> Layout {
        Layout { output: Output::Nv12, width: 0, height: 0, stride: 0, colour: Colour::UNSTATED }
    }
}

/// The colours that a media type states, by its two numbers for them.
fn colour(matrix: Option<u32>, range: Option<u32>) -> Colour {
    Colour {
        matrix: if matrix == Some(MFVideoTransferMatrix_BT709.0 as u32) { Matrix::Bt709 } else { Colour::UNSTATED.matrix },
        full_range: range == Some(MFNominalRange_0_255.0 as u32),
    }
}

// The slot between the camera's thread and whoever reads the camera.

/// A picture as Media Foundation gave it.
struct Picture {
    bytes: Vec<u8>,
    layout: Layout,
    at: Instant,
}

impl Default for Picture {
    fn default() -> Picture {
        Picture { bytes: Vec::new(), layout: Layout::default(), at: Instant::now() }
    }
}

impl Picture {
    fn samples(&self) -> Result<Samples<'_>, Error> {
        let Layout { output, width, height, stride, .. } = self.layout;
        let plane = |begin: usize, width: usize, height: usize| {
            let bytes = self.bytes.get(begin..).ok_or_else(|| error("a camera's picture is shorter than its size"))?;
            Ok::<_, Error>(Plane { width, height, stride, bytes })
        };
        Ok(match output {
            Output::Yuy2 => Samples::Yuy2(plane(0, 2 * width, height)?),
            Output::Nv12 => Samples::Nv12 { y: plane(0, width, height)?, uv: plane(stride * height, width.next_multiple_of(2), height.div_ceil(2))? },
        })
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
    fn put(&self, write: impl FnOnce(&mut Picture) -> Result<(), String>) -> Result<(), String> {
        let mut state = self.lock();
        // Half written it is nobody's.
        state.fresh = false;
        write(&mut state.picture)?;
        state.fresh = true;
        self.changed.notify_all();
        Ok(())
    }

    /// The first reason stays.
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
    maker: FrameMaker,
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
            let frame = self.taken.samples().and_then(|samples| self.maker.frame(&samples, self.taken.layout.colour, self.taken.at));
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

// The camera's thread.

/// What the thread hears.
enum News {
    Read(Read),
    /// Nothing asked for is under way any more.
    Flushed,
    /// The camera is dropped.
    Stop,
}

/// The answer to one request for a picture.
struct Read {
    status: HRESULT,
    flags: u32,
    sample: Option<IMFSample>,
}

// SAFETY: a sample may be used from any thread, as Media Foundation's own threads do.
unsafe impl Send for Read {}

type Answer = Result<(), String>;

fn run(id: &str, slot: &Slot, news: (Sender<News>, Receiver<News>), events: &dyn Fn(CameraEvent), opened: &Sender<Answer>) {
    match capture(id, slot, news, events, opened) {
        // Without an answer yet it is the opening that failed; whoever opens hears it there.
        Err(reason) => {
            let _ = opened.send(Err(reason));
        }
        Ok(None) => {}
        // The device is closed by now: who hears of it can open it again.
        Ok(Some(Over::Gone(reason) | Over::Failed(reason))) => {
            tracing::info!(camera = id, reason, "a camera ended");
            events(CameraEvent::Ended(reason));
        }
    }
}

/// Opens the camera and reads it until it ends or is dropped, `None` for the latter. The device is
/// closed when this returns.
fn capture(id: &str, slot: &Slot, (tell, news): (Sender<News>, Receiver<News>), events: &dyn Fn(CameraEvent), opened: &Sender<Answer>) -> Result<Option<Over>, String> {
    let media = MediaFoundation::start()?;
    let source = Source(media.source(id).map_err(|e| describe("the camera cannot be opened", &e))?);
    let reader = media.reader(&source.0, &Callback::make(tell)).map_err(|e| describe("the camera cannot be read", &e))?;
    let mode = set_up(&media, &reader)?;
    let mut feed = Feed { media: &media, reader, news, layout: Layout::default(), clock: CaptureClock::default() };
    feed.layout = feed.current().map_err(|e| describe("the camera's pictures cannot be read", &e))?;
    tracing::debug!(?mode, layout = ?feed.layout, "a camera opened");
    let _ = opened.send(Ok(()));
    let over = feed.read(slot, |layout| {
        // Even sides, which the pictures that are sent have.
        let (width, height) = (layout.width as u32 & !1, layout.height as u32 & !1);
        events(CameraEvent::Ready { width, height, fps: mode.fps, format: mode.format.name() });
    });
    // Said before the device is closed, which may take its time.
    if let Some(over) = &over {
        slot.end(over.clone());
    }
    feed.close(&source);
    Ok(over)
}

/// What Media Foundation calls with each picture: it hands them to the camera's thread. The reader
/// holds it, and so do the calls under way.
#[repr(C)]
struct Callback {
    // First, where COM looks for it.
    functions: &'static IMFSourceReaderCallback_Vtbl,
    references: AtomicU32,
    tell: Sender<News>,
}

static CALLBACK: IMFSourceReaderCallback_Vtbl = IMFSourceReaderCallback_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: Callback::query, AddRef: Callback::add, Release: Callback::release },
    OnReadSample: Callback::on_read,
    OnFlush: Callback::on_flush,
    OnEvent: Callback::on_event,
};

// Written out, since the macro for it needs a crate that this one does not name. In each function
// `this` is a `Callback` that lives, since the caller holds a reference.
impl Callback {
    fn make(tell: Sender<News>) -> IMFSourceReaderCallback {
        let this = Box::new(Callback { functions: &CALLBACK, references: AtomicU32::new(1), tell });
        // SAFETY: it begins with the interface's functions, and its one reference goes to what is made.
        unsafe { IMFSourceReaderCallback::from_raw(Box::into_raw(this).cast()) }
    }

    unsafe extern "system" fn query(this: *mut c_void, wanted: *const GUID, to: *mut *mut c_void) -> HRESULT {
        // SAFETY: COM gives an interface's name to read and a pointer to write.
        unsafe {
            if to.is_null() || wanted.is_null() {
                return E_POINTER;
            }
            if *wanted != IUnknown::IID && *wanted != IMFSourceReaderCallback::IID {
                *to = std::ptr::null_mut();
                return E_NOINTERFACE;
            }
            Callback::add(this);
            *to = this;
        }
        S_OK
    }

    unsafe extern "system" fn add(this: *mut c_void) -> u32 {
        // SAFETY: alive, see above.
        unsafe { &*this.cast::<Callback>() }.references.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: alive, see above.
        let left = unsafe { &*this.cast::<Callback>() }.references.fetch_sub(1, Ordering::Release) - 1;
        if left == 0 {
            fence(Ordering::Acquire);
            // SAFETY: made by a `Box`, and that was the last reference.
            drop(unsafe { Box::from_raw(this.cast::<Callback>()) });
        }
        left
    }

    unsafe extern "system" fn on_read(this: *mut c_void, status: HRESULT, _stream: u32, flags: u32, _time: i64, sample: *mut c_void) -> HRESULT {
        // SAFETY: alive, see above; the sample is null or alive during the call, and a clone holds it.
        let (this, sample) = unsafe { (&*this.cast::<Callback>(), IMFSample::from_raw_borrowed(&sample).cloned()) };
        // Nobody listens once the camera is closed.
        let _ = this.tell.send(News::Read(Read { status, flags, sample }));
        S_OK
    }

    unsafe extern "system" fn on_flush(this: *mut c_void, _stream: u32) -> HRESULT {
        // SAFETY: alive, see above.
        let _ = unsafe { &*this.cast::<Callback>() }.tell.send(News::Flushed);
        S_OK
    }

    unsafe extern "system" fn on_event(_this: *mut c_void, _stream: u32, _event: *mut c_void) -> HRESULT {
        S_OK
    }
}

// Media Foundation.

/// What is called of its libraries.
struct Api {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    system_time: unsafe extern "system" fn() -> i64,
    create_attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
    create_media_type: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
    enumerate: unsafe extern "system" fn(*mut c_void, *mut *mut Option<IMFActivate>, *mut u32) -> HRESULT,
    create_source: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    create_reader: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: PCWSTR, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(library: *mut c_void, name: PCSTR) -> *mut c_void;
}

/// Looks for a library in the system's folder alone.
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;

impl Api {
    fn get() -> Result<&'static Api, String> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(Api::load).as_ref().ok_or_else(|| "this Windows has no Media Foundation, which cameras need (the Media Feature Pack brings it)".into())
    }

    /// The libraries stay loaded as long as the program runs.
    fn load() -> Option<Api> {
        // SAFETY: a name that ends in a zero; the reserved handle is null.
        let library = |name: PCWSTR| Some(unsafe { LoadLibraryExW(name, std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }).filter(|library| !library.is_null());
        let (platform, sources, readers) = (library(w!("mfplat.dll"))?, library(w!("mf.dll"))?, library(w!("mfreadwrite.dll"))?);
        // SAFETY: each function is taken with the signature its documentation gives.
        unsafe {
            Some(Api {
                startup: function(platform, s!("MFStartup"))?,
                shutdown: function(platform, s!("MFShutdown"))?,
                system_time: function(platform, s!("MFGetSystemTime"))?,
                create_attributes: function(platform, s!("MFCreateAttributes"))?,
                create_media_type: function(platform, s!("MFCreateMediaType"))?,
                enumerate: function(sources, s!("MFEnumDeviceSources"))?,
                create_source: function(sources, s!("MFCreateDeviceSource"))?,
                create_reader: function(readers, s!("MFCreateSourceReaderFromMediaSource"))?,
            })
        }
    }
}

/// The function `name` of a loaded library.
///
/// # Safety
/// `F` is a function pointer with that function's signature.
unsafe fn function<F: Copy>(library: *mut c_void, name: PCSTR) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
    // SAFETY: a loaded library and a name that ends in a zero.
    let address = unsafe { GetProcAddress(library, name) };
    // SAFETY: not null and of the same size, and the caller answers for the type.
    (!address.is_null()).then(|| unsafe { std::mem::transmute_copy(&address) })
}

/// COM on this thread, left with it.
struct Com {
    entered: bool,
    /// It belongs to its thread.
    _thread: PhantomData<*const ()>,
}

impl Com {
    fn enter() -> Com {
        // SAFETY: no pointer is given. A thread that is in COM another way stays so, which will do too.
        Com { entered: unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok(), _thread: PhantomData }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.entered {
            // SAFETY: entered on this thread, once.
            unsafe { CoUninitialize() };
        }
    }
}

/// Media Foundation, started. Whatever comes from it goes before this does.
struct MediaFoundation {
    api: &'static Api,
    _com: Com,
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: one for each start.
        let _ = unsafe { (self.api.shutdown)() };
    }
}

/// The object a function of Media Foundation writes the pointer of.
fn made<T: Interface>(make: impl FnOnce(*mut *mut c_void) -> HRESULT) -> windows::core::Result<T> {
    let mut object = std::ptr::null_mut();
    make(&mut object).ok()?;
    if object.is_null() {
        return Err(E_POINTER.into());
    }
    // SAFETY: the function succeeded and wrote an object of this interface, whose one reference is ours.
    Ok(unsafe { T::from_raw(object) })
}

impl MediaFoundation {
    fn start() -> Result<MediaFoundation, String> {
        let api = Api::get()?;
        let com = Com::enter();
        // SAFETY: takes two numbers.
        unsafe { (api.startup)(MF_VERSION, MFSTARTUP_LITE) }.ok().map_err(|e| format!("Media Foundation does not start: {e}"))?;
        Ok(MediaFoundation { api, _com: com })
    }

    fn attributes(&self) -> windows::core::Result<IMFAttributes> {
        // SAFETY: the pointer is written to.
        made(|to| unsafe { (self.api.create_attributes)(to, 2) })
    }

    /// Attributes that name the kind of device that cameras are.
    fn camera_attributes(&self) -> windows::core::Result<IMFAttributes> {
        let attributes = self.attributes()?;
        // SAFETY: both are read during the call.
        unsafe { attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID) }?;
        Ok(attributes)
    }

    fn cameras(&self) -> windows::core::Result<Vec<CameraInfo>> {
        let attributes = self.camera_attributes()?;
        let (mut found, mut count) = (std::ptr::null_mut(), 0);
        // SAFETY: both are written to.
        unsafe { (self.api.enumerate)(attributes.as_raw(), &mut found, &mut count) }.ok()?;
        let mut cameras = Vec::new();
        for at in 0..count as usize {
            // SAFETY: the array has `count` devices, each taken out once and so released once.
            let Some(device) = (unsafe { found.add(at).read() }) else { continue };
            let Some(id) = text(&device, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK) else { continue };
            let name = text(&device, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).filter(|name| !name.trim().is_empty());
            cameras.push(CameraInfo { name: name.unwrap_or_else(|| id.clone()), id });
        }
        // SAFETY: the array is ours to free, by this function.
        unsafe { CoTaskMemFree(Some(found.cast_const().cast())) };
        Ok(cameras)
    }

    fn source(&self, id: &str) -> windows::core::Result<IMFMediaSource> {
        let attributes = self.camera_attributes()?;
        // SAFETY: the text lives until the call returns.
        unsafe { attributes.SetString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, &HSTRING::from(id)) }?;
        // SAFETY: live attributes; the pointer is written to.
        made(|to| unsafe { (self.api.create_source)(attributes.as_raw(), to) })
    }

    /// A reader that gives its pictures to `callback`.
    fn reader(&self, source: &IMFMediaSource, callback: &IMFSourceReaderCallback) -> windows::core::Result<IMFSourceReader> {
        let attributes = self.attributes()?;
        // SAFETY: a number and live objects; the pointer is written to.
        unsafe {
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            attributes.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, callback)?;
        }
        made(|to| unsafe { (self.api.create_reader)(source.as_raw(), attributes.as_raw(), to) })
    }

    /// When Media Foundation's clock said `stamp`, in its steps of 100 ns, if that is not to come.
    fn when(&self, stamp: u64) -> Option<Instant> {
        // SAFETY: reads a clock.
        let age = unsafe { (self.api.system_time)() }.checked_sub_unsigned(stamp)?;
        Instant::now().checked_sub(Duration::from_nanos(u64::try_from(age).ok()?.checked_mul(100)?))
    }
}

/// A text among a device's attributes.
fn text(device: &IMFActivate, key: &GUID) -> Option<String> {
    let (mut text, mut length) = (PWSTR::null(), 0);
    // SAFETY: both are written to. The text ends in a zero and is ours to free, by that function.
    unsafe {
        device.GetAllocatedString(key, &mut text, &mut length).ok()?;
        let owned = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.as_ptr().cast_const().cast()));
        Some(owned)
    }
}

/// The open device, closed when this is dropped at the latest.
struct Source(IMFMediaSource);

impl Source {
    /// Closes the device.
    fn shut_down(&self) {
        // SAFETY: a live source. An error says that it is shut down.
        let _ = unsafe { self.0.Shutdown() };
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// `error` in words for whoever wants to use the camera, after `what`.
fn describe(what: &str, error: &windows::core::Error) -> String {
    let hint = match error.code() {
        E_ACCESSDENIED => "Windows does not allow it: camera access for desktop apps, under Privacy & security in its settings",
        MF_E_HW_MFT_FAILED_START_STREAMING | MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED => "another program may be using it",
        _ => return format!("{what}: {error}"),
    };
    format!("{what}, {hint} ({error})")
}

/// How the camera ended whose read gave `error`.
fn over(error: &windows::core::Error) -> Over {
    if error.code() == MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED {
        return Over::Gone("the camera was unplugged or turned off".into());
    }
    Over::Failed(describe("the camera failed", error))
}

fn number(attributes: &IMFAttributes, key: &GUID) -> Option<u32> {
    // SAFETY: the key is read during the call.
    unsafe { attributes.GetUINT32(key) }.ok()
}

fn numbers(attributes: &IMFAttributes, key: &GUID) -> Option<(u32, u32)> {
    // SAFETY: the key is read during the call.
    unsafe { attributes.GetUINT64(key) }.ok().map(pair)
}

/// The modes the camera has, each with Media Foundation's own words for it.
fn modes(reader: &IMFSourceReader) -> windows::core::Result<Vec<(Mode, IMFMediaType)>> {
    let mut modes = Vec::new();
    for at in 0.. {
        // SAFETY: takes two numbers.
        let native = match unsafe { reader.GetNativeMediaType(VIDEO, at) } {
            Ok(native) => native,
            Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
            Err(e) => return Err(e),
        };
        // SAFETY: the key is read during the call.
        let (subtype, size) = (unsafe { native.GetGUID(&MF_MT_SUBTYPE) }, numbers(&native, &MF_MT_FRAME_SIZE));
        let (Ok(subtype), Some((width, height))) = (subtype, size) else { continue };
        let fps = whole_rate(numbers(&native, &MF_MT_FRAME_RATE).unwrap_or_default());
        modes.push((Mode { format: Format::of(subtype), width, height, fps }, native));
    }
    Ok(modes)
}

/// Sets the reader to the camera's best mode of those it can make NV12 or else YUY2 of.
fn set_up(media: &MediaFoundation, reader: &IMFSourceReader) -> Result<Mode, String> {
    let (modes, natives): (Vec<Mode>, Vec<IMFMediaType>) = modes(reader).map_err(|e| describe("the camera does not say what it gives", &e))?.into_iter().unzip();
    tracing::debug!(?modes, "what a camera gives");
    let mut refused = None;
    for at in in_order(&modes) {
        for output in [Output::Nv12, Output::Yuy2] {
            match ask(media, reader, &natives[at], output) {
                Ok(()) => return Ok(modes[at]),
                Err(e) => {
                    tracing::debug!(mode = ?modes[at], ?output, error = %e, "a camera's mode was refused");
                    refused.get_or_insert((modes[at], e));
                }
            }
        }
    }
    Err(match refused {
        Some((mode, e)) => describe(&format!("Windows makes no usable picture of what the camera gives ({} at {}x{})", mode.format.name(), mode.width, mode.height), &e),
        None => format!("the camera gives no picture that can be used (none of its {} modes is at {LEAST_FPS} a second or more)", modes.len()),
    })
}

/// Asks for `output` made of the camera's `native` pictures, in their size and rate.
fn ask(media: &MediaFoundation, reader: &IMFSourceReader, native: &IMFMediaType, output: Output) -> windows::core::Result<()> {
    // SAFETY: live objects; every key and value is read during its call, and the pointer is written to.
    unsafe {
        // The camera's sound or its still pictures, if it has them, are not asked for.
        reader.SetStreamSelection(ALL_STREAMS, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        reader.cast::<IMFSourceReaderEx>()?.SetNativeMediaType(VIDEO, native)?;
        let wanted: IMFMediaType = made(|to| (media.api.create_media_type)(to))?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &output.subtype())?;
        for key in [&MF_MT_FRAME_SIZE, &MF_MT_FRAME_RATE] {
            if let Ok(value) = native.GetUINT64(key) {
                wanted.SetUINT64(key, value)?;
            }
        }
        reader.SetCurrentMediaType(VIDEO, None, &wanted)
    }
}

/// The camera's pictures as they come.
struct Feed<'a> {
    media: &'a MediaFoundation,
    // In the order they are dropped in: what comes after the reader has gone finds nobody.
    reader: IMFSourceReader,
    news: Receiver<News>,
    layout: Layout,
    clock: CaptureClock,
}

impl Feed<'_> {
    /// How the pictures lie in memory from now on.
    fn current(&self) -> windows::core::Result<Layout> {
        // SAFETY: takes a number; the key is read during the call.
        let (current, subtype) = unsafe {
            let current = self.reader.GetCurrentMediaType(VIDEO)?;
            let subtype = current.GetGUID(&MF_MT_SUBTYPE)?;
            (current, subtype)
        };
        let output = if subtype == MFVideoFormat_YUY2 { Output::Yuy2 } else { Output::Nv12 };
        let (width, height) = numbers(&current, &MF_MT_FRAME_SIZE).unwrap_or_default();
        let (width, height) = (width as usize, height as usize);
        // Stated as a signed number: below zero for a picture from the bottom up, which neither is.
        let stated = number(&current, &MF_MT_DEFAULT_STRIDE).and_then(|stride| usize::try_from(stride.cast_signed()).ok());
        let (matrix, range) = (number(&current, &MF_MT_YUV_MATRIX), number(&current, &MF_MT_VIDEO_NOMINAL_RANGE));
        tracing::debug!(?output, width, height, ?stated, ?matrix, ?range, "what Media Foundation makes of a camera's pictures");
        Ok(Layout { output, width, height, stride: stated.unwrap_or(0).max(output.line(width)), colour: colour(matrix, range) })
    }

    /// Asks for the next picture. The answer comes as news.
    fn ask(&self) -> Result<(), Over> {
        // SAFETY: takes numbers; a reader with a callback writes to none of the pointers.
        unsafe { self.reader.ReadSample(VIDEO, 0, None, None, None, None) }.map_err(|e| over(&e))
    }

    /// Puts the pictures into the slot until the camera ends or is dropped, `None` for the latter.
    /// `ready` hears of the first one.
    fn read(&mut self, slot: &Slot, ready: impl FnOnce(&Layout)) -> Option<Over> {
        let (opened, mut last, mut ready) = (Instant::now(), None, Some(ready));
        if let Err(over) = self.ask() {
            return Some(over);
        }
        loop {
            match self.news.recv_timeout(LOOK) {
                Ok(News::Stop) | Err(RecvTimeoutError::Disconnected) => return None,
                Ok(News::Flushed) | Err(RecvTimeoutError::Timeout) => {}
                Ok(News::Read(read)) => match self.put(read, slot).and_then(|is_picture| self.ask().map(|()| is_picture)) {
                    Err(over) => return Some(over),
                    Ok(false) => {}
                    Ok(true) => {
                        last = Some(Instant::now());
                        if let Some(ready) = ready.take() {
                            ready(&self.layout);
                        }
                    }
                },
            }
            let unreadable = slot.lock().unreadable.clone();
            if let Some(reason) = failure(opened, last, unreadable.as_ref(), Instant::now()) {
                return Some(Over::Failed(reason));
            }
        }
    }

    /// Closes the device. What was asked for is given up first: a reader let go of while the device
    /// under it is shut down in the middle of its start does not return.
    fn close(self, source: &Source) {
        // SAFETY: takes a number. With a callback it returns at once, and `News::Flushed` follows.
        let flushed = unsafe { self.reader.Flush(VIDEO) };
        let until = Instant::now() + GIVEN_UP;
        while flushed.is_ok() {
            match self.news.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(News::Flushed) => break,
                Ok(_) => {}
                Err(_) => {
                    tracing::warn!("Media Foundation does not give up a camera's picture");
                    break;
                }
            }
        }
        source.shut_down();
    }

    /// Puts the picture of `read` into the slot. `false` when there is none.
    fn put(&mut self, read: Read, slot: &Slot) -> Result<bool, Over> {
        let arrived = Instant::now();
        read.status.ok().map_err(|e| over(&e))?;
        let is_set = |flag: i32| read.flags & flag as u32 != 0;
        if is_set(MF_SOURCE_READERF_ERROR.0) {
            return Err(Over::Failed("the camera failed".into()));
        }
        if is_set(MF_SOURCE_READERF_ENDOFSTREAM.0) {
            return Err(Over::Gone("the camera ended its pictures".into()));
        }
        if is_set(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) {
            self.layout = self.current().map_err(|e| over(&e))?;
        }
        // None for a gap in the pictures.
        let Some(sample) = read.sample else { return Ok(false) };
        // SAFETY: the key is read during the call.
        let stamp = unsafe { sample.GetUINT64(&MFSampleExtension_DeviceTimestamp) }.ok();
        let at = self.clock.stamp(arrived, stamp.and_then(|stamp| self.media.when(stamp)));
        // One that cannot be copied is passed over: too many of them are the silence that ends the camera.
        let copied = slot.put(|picture| copy(&sample, self.layout, at, picture));
        Ok(copied.inspect_err(|reason| tracing::debug!(reason, "a camera's picture was not copied")).is_ok())
    }
}

/// Copies a picture out of Media Foundation's memory packed at tight width stride so NV12's UV
/// plane starts immediately after `line(width) * height` bytes instead of at an aligned height.
fn copy(sample: &IMFSample, layout: Layout, at: Instant, to: &mut Picture) -> Result<(), String> {
    let failed = |e: windows::core::Error| format!("a camera's picture cannot be reached: {e}");
    let tight = layout.output.line(layout.width);
    // SAFETY: a live sample. One that is in one piece already gives that piece.
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(failed)?;
    to.bytes.clear();
    match buffer.cast::<IMF2DBuffer>() {
        Ok(buffer) => copy_lines(&buffer, &mut to.bytes),
        Err(_) => copy_all(&buffer, &mut to.bytes),
    }
    .map_err(failed)?;
    to.layout = Layout { stride: tight, ..layout };
    to.at = at;
    Ok(())
}

/// Memory that knows its lines: packed contiguously from each 2D subresource offset at tight width
/// stride via `ContiguousCopyTo`.
fn copy_lines(buffer: &IMF2DBuffer, to: &mut Vec<u8>) -> windows::core::Result<()> {
    // SAFETY: `GetContiguousLength` returns the exact byte count written by `ContiguousCopyTo`.
    unsafe {
        let length = buffer.GetContiguousLength()? as usize;
        to.resize(length, 0);
        buffer.ContiguousCopyTo(to)
    }
}

fn copy_all(buffer: &IMFMediaBuffer, to: &mut Vec<u8>) -> windows::core::Result<()> {
    let (mut start, mut length) = (std::ptr::null_mut(), 0);
    // SAFETY: both are written to, and until the unlocking `length` bytes from `start` on can be read.
    unsafe {
        buffer.Lock(&mut start, None, Some(&mut length))?;
        to.extend_from_slice(std::slice::from_raw_parts(start, length as usize));
        buffer.Unlock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (u32, u32) = (1280, 720);

    fn mode(format: Format, (width, height): (u32, u32), fps: u32) -> Mode {
        Mode { format, width, height, fps }
    }

    fn first(modes: &[Mode]) -> Option<Mode> {
        in_order(modes).first().map(|&at| modes[at])
    }

    #[test]
    fn a_camera_is_opened_at_720p_and_30_uncompressed_if_it_can_else_as_mjpg() {
        let mjpg = mode(Format::Mjpg, HD, 30);
        let raw = mode(Format::Nv12, HD, 30);
        let others = [mode(Format::Mjpg, (1920, 1080), 30), mode(Format::Yuy2, HD, 10), mode(Format::Yuy2, (640, 480), 30), mode(Format::H264, HD, 30)];
        assert_eq!(first(&[&others[..], &[mjpg]].concat()), Some(mjpg));
        assert_eq!(first(&[&others[..], &[mjpg, raw]].concat()), Some(raw));
        // Faster than 30 will do, compressed before slower than that uncompressed.
        assert_eq!(first(&[mode(Format::Yuy2, HD, 20), mode(Format::Mjpg, HD, 60)]), Some(mode(Format::Mjpg, HD, 60)));
        assert_eq!(first(&[mode(Format::Mjpg, HD, 60), mjpg]), Some(mjpg));
    }

    #[test]
    fn a_camera_without_720p_at_30_is_opened_at_its_largest_size_within_it_at_15_or_more() {
        let vga = mode(Format::Yuy2, (640, 480), 30);
        assert_eq!(first(&[mode(Format::Yuy2, HD, 10), mode(Format::Mjpg, (320, 240), 30), vga]), Some(vga));
        assert_eq!(first(&[vga, mode(Format::Yuy2, HD, 15)]), Some(mode(Format::Yuy2, HD, 15)));
        assert_eq!(first(&[mode(Format::Yuy2, HD, 14)]), None);
    }

    #[test]
    fn falls_back_to_portrait_or_larger_modes_when_no_720p_landscape_exists() {
        let portrait = mode(Format::Yuy2, (720, 1280), 30);
        let fhd = mode(Format::Mjpg, (1920, 1080), 30);
        let uhd = mode(Format::Mjpg, (3840, 2160), 30);
        // Only 1080p dongle: accepted instead of rejecting the camera.
        assert_eq!(first(&[mode(Format::Yuy2, HD, 14), fhd, uhd]), Some(fhd));
        // Portrait phone webcam (720x1280) is smaller than 1080p so it wins over 1080p/4K.
        assert_eq!(first(&[mode(Format::Yuy2, HD, 14), fhd, portrait, uhd]), Some(portrait));
        // A <= 720p landscape mode still wins when present.
        let vga = mode(Format::Yuy2, (640, 480), 30);
        assert_eq!(first(&[fhd, portrait, vga]), Some(vga));
    }

    #[test]
    fn the_modes_after_the_first_are_the_next_best_ones() {
        let modes = [mode(Format::Mjpg, (640, 480), 30), mode(Format::Other, HD, 30), mode(Format::Yuy2, HD, 5), mode(Format::Mjpg, HD, 30)];
        assert_eq!(in_order(&modes), [3, 1, 0]);
    }

    #[test]
    fn a_rate_is_told_to_the_nearest_whole_and_one_not_stated_taken_for_30() {
        assert_eq!([(30_000, 1_001), (15, 2), (10_000_000, 333_333), (0, 0), (30, 0)].map(whole_rate), [30, 8, 30, 30, 30]);
        assert_eq!(pair((1280 << 32) | 720), HD);
    }

    #[test]
    fn samples_are_in_the_colours_that_are_stated_and_in_bt_601_and_limited_range_without() {
        assert_eq!(colour(None, None), Colour::UNSTATED);
        assert_eq!(colour(Some(0), Some(0)), Colour::UNSTATED);
        assert_eq!(colour(Some(2), Some(1)), Colour { matrix: Matrix::Bt601, full_range: true });
        assert_eq!(colour(Some(1), Some(2)), Colour { matrix: Matrix::Bt709, full_range: false });
    }

    fn picture(output: Output, (width, height): (usize, usize), stride: usize, bytes: Vec<u8>) -> Picture {
        Picture { bytes, layout: Layout { output, width, height, stride, colour: Colour { matrix: Matrix::Bt709, full_range: false } }, at: Instant::now() }
    }

    /// Four by two pixels in lines of 10 bytes, with 200 in what is between them.
    fn small() -> [Picture; 2] {
        let nv12 = vec![20, 21, 22, 23, 200, 200, 200, 200, 200, 200, 30, 31, 32, 33, 200, 200, 200, 200, 200, 200, 100, 140, 101, 141];
        let yuy2 = vec![20, 100, 21, 140, 22, 101, 23, 141, 200, 200, 30, 100, 31, 140, 32, 101, 33, 141];
        [picture(Output::Nv12, (4, 2), 10, nv12), picture(Output::Yuy2, (4, 2), 10, yuy2)]
    }

    fn put(slot: &Slot, picture: Picture) {
        slot.put(|to| { *to = picture; Ok(()) }).unwrap();
    }

    fn reader() -> (Arc<Slot>, Reader) {
        let slot = Arc::new(Slot::default());
        (slot.clone(), Reader { slot, taken: Picture::default(), maker: FrameMaker::new() })
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[test]
    fn either_kind_of_picture_is_read_without_what_lies_between_its_lines() {
        for picture in small() {
            let (slot, mut reader) = reader();
            let at = picture.at;
            put(&slot, picture);
            let Ok(Produced::Frame(frame)) = reader.next(soon()) else { panic!("no picture") };
            assert_eq!((frame.picture.width(), frame.picture.height(), frame.capture_time), (4, 2, at));
            let planes = frame.picture.planes();
            let is = [planes[0].line(0), planes[0].line(1), planes[1].line(0), planes[2].line(0)].map(<[u8]>::to_vec);
            assert_eq!(is, [vec![20, 21, 22, 23], vec![30, 31, 32, 33], vec![100, 101], vec![140, 141]]);
        }
    }

    #[test]
    fn a_reader_gets_the_newest_picture_once_and_waits_no_longer_than_it_may() {
        let (slot, mut reader) = reader();
        assert!(matches!(reader.next(Instant::now()), Ok(Produced::Idle)));
        let [older, newer] = small();
        let at = newer.at + Duration::from_millis(33);
        put(&slot, older);
        put(&slot, Picture { at, ..newer });
        assert!(matches!(reader.next(soon()), Ok(Produced::Frame(frame)) if frame.capture_time == at));
        let asked = Instant::now();
        assert!(matches!(reader.next(asked + Duration::from_millis(20)), Ok(Produced::Idle)));
        assert!(asked.elapsed() >= Duration::from_millis(20));
        // One that comes while it waits.
        let [picture, _] = small();
        std::thread::scope(|scope| {
            scope.spawn(|| put(&slot, picture));
            assert!(matches!(reader.next(soon()), Ok(Produced::Frame(_))));
        });
    }

    #[test]
    fn a_reader_hears_that_the_camera_went_or_failed_even_with_a_picture_left() {
        let (slot, mut gone) = reader();
        put(&slot, small().into_iter().next().unwrap());
        slot.end(Over::Gone("unplugged".into()));
        assert!(matches!(gone.next(soon()), Ok(Produced::End)));
        let (slot, mut failed) = reader();
        slot.end(Over::Failed("broken".into()));
        // The first reason stays.
        slot.end(Over::Gone("unplugged".into()));
        assert!(failed.next(soon()).unwrap_err().to_string().contains("broken"));
    }

    #[test]
    fn a_picture_that_cannot_be_read_or_copied_is_passed_over() {
        let (slot, mut reader) = reader();
        let [mut short, good] = small();
        short.bytes.truncate(21);
        put(&slot, short);
        assert!(matches!(reader.next(Instant::now() + Duration::from_millis(1)), Ok(Produced::Idle)));
        assert!(slot.lock().unreadable.is_some());
        put(&slot, good);
        assert!(matches!(reader.next(soon()), Ok(Produced::Frame(_))));
        assert!(slot.lock().unreadable.is_none());
        // Half written, it is not handed over in the place of the one before.
        put(&slot, small().into_iter().next().unwrap());
        assert!(slot.put(|_| Err("no memory".into())).is_err());
        assert!(matches!(reader.next(Instant::now()), Ok(Produced::Idle)));
    }

    #[test]
    fn a_camera_that_gives_nothing_or_nothing_readable_has_failed_after_its_time() {
        let opened = Instant::now();
        let after = |ms: u64| opened + Duration::from_millis(ms);
        let failed = |last: Option<u64>, unreadable: Option<(u64, u64)>, now: u64| {
            let run = unreadable.map(|(first, last)| Unreadable { first: after(first), last: after(last), reason: "broken".into() });
            failure(opened, last.map(after), run.as_ref(), after(now))
        };
        assert_eq!(failed(None, None, 7_999), None);
        assert_eq!(failed(None, None, 8_000).as_deref(), Some("the camera gave no picture within 8 s"));
        assert_eq!(failed(Some(9_000), None, 13_999), None);
        assert_eq!(failed(Some(9_000), None, 14_000).as_deref(), Some("the camera has given no picture for 5 s"));
        assert_eq!(failed(Some(9_000), Some((4_001, 9_000)), 9_000), None);
        assert_eq!(failed(Some(9_000), Some((4_000, 9_000)), 9_000).as_deref(), Some("the camera's pictures cannot be read: broken"));
    }

    #[test]
    fn a_camera_taken_away_has_gone_and_any_other_error_is_a_failure_in_words() {
        let ended = |code: HRESULT| over(&windows::core::Error::from(code));
        assert!(matches!(ended(MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED), Over::Gone(_)));
        assert!(matches!(ended(E_ACCESSDENIED), Over::Failed(text) if text.contains("Privacy") && text.contains("0x80070005")));
        assert!(matches!(ended(MF_E_HW_MFT_FAILED_START_STREAMING), Over::Failed(text) if text.contains("another program")));
        assert!(matches!(ended(E_POINTER), Over::Failed(text) if text.contains("0x80004003")));
    }

    #[test]
    fn what_is_called_with_a_picture_hands_on_the_answer_and_goes_with_its_last_reference() {
        let (tell, news) = mpsc::channel();
        let callback = Callback::make(tell);
        let other: IMFSourceReaderCallback = callback.cast::<IUnknown>().unwrap().cast().unwrap();
        assert!(callback.cast::<IMFSourceReader>().is_err());
        drop(callback);
        // SAFETY: a live callback; no sample is given.
        unsafe { other.OnReadSample(E_POINTER, 0, 3, 0, None) }.unwrap();
        assert!(matches!(news.try_recv(), Ok(News::Read(Read { status: E_POINTER, flags: 3, sample: None }))));
        assert!(matches!(news.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(other);
        assert!(matches!(news.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    fn the_cameras_are_listed_whether_or_not_there_are_any() {
        let cameras = list_cameras().unwrap();
        assert!(cameras.iter().all(|camera| !camera.id.is_empty() && !camera.name.is_empty()), "{cameras:?}");
    }

    #[test]
    fn a_camera_that_is_not_there_is_an_error_of_the_opening_and_no_event() {
        let (events, told) = mpsc::channel();
        let camera = open_camera(r"\\?\usb#vid_0000&pid_0000#none#{e5323777-f976-4f5b-9b55-b94699c46e44}\global", move |event| {
            let _ = events.send(event);
        });
        assert!(camera.is_err_and(|e| e.to_string().contains("cannot be opened")));
        // The camera's thread, which had the other end, is gone.
        assert_eq!(told.recv(), Err(mpsc::RecvError));
    }

    #[test]
    fn tight_stride_matches_contiguous_nv12_and_yuy2_layouts() {
        assert_eq!(Output::Nv12.line(4), 4);
        assert_eq!(Output::Nv12.line(5), 6);
        assert_eq!(Output::Yuy2.line(4), 8);
        assert_eq!(Output::Yuy2.line(5), 10);
        // Contiguously packed NV12 places UV right at `line(width) * height`, not an aligned height.
        let stride = Output::Nv12.line(4);
        let mut bytes = vec![10u8; stride * 2];
        bytes.extend_from_slice(&[100, 140, 101, 141]);
        let pic = picture(Output::Nv12, (4, 2), stride, bytes);
        let Samples::Nv12 { y, uv } = pic.samples().unwrap() else { panic!("expected nv12") };
        assert_eq!((y.stride, uv.stride, uv.bytes), (4, 4, &[100, 140, 101, 141][..]));
    }
}
