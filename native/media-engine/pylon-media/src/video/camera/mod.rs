// Cameras: which there are, their pictures as they come, and the source that sends them. Each
// system's capture is in `linux.rs` and `windows.rs`.
//
// A camera gives its pictures in one of a few formats and in colours of its own. All of them leave
// here the same: planar, one chroma sample for every 2x2 pixels at their centre, BT.709 in limited
// range, which is what the encoder states in its stream (`software/convert.rs`).

#[cfg(target_os = "linux")]
pub mod linux;
mod mjpeg;
mod source;
mod synthetic;
#[cfg(target_os = "windows")]
pub mod windows;

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use super::{
    Produced, RawFrame,
    software::picture::{I420, PicturePool, Plane},
};
use crate::Error;

pub use mjpeg::Mjpeg;
pub use source::CameraSource;
pub use synthetic::{SyntheticCamera, open_synthetic};

#[cfg(target_os = "linux")]
use self::linux as system;
#[cfg(target_os = "windows")]
use self::windows as system;

/// A camera that can be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
}

/// What an open camera tells of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraEvent {
    /// Pictures come, of this size and rate, from the device's `format`.
    Ready { width: u32, height: u32, fps: u32, format: &'static str },
    /// The camera went away or failed.
    Ended(String),
}

/// One picture from a camera, in BT.709 and limited range (`FrameMaker`, `Mjpeg`).
#[derive(Debug)]
pub struct I420Frame {
    pub picture: I420,
    pub capture_time: Instant,
}

impl RawFrame for I420Frame {
    fn capture_time(&self) -> Instant {
        self.capture_time
    }
}

/// An open camera. Dropping it closes the device before the drop returns.
pub trait Camera: Send {
    /// The newest picture not handed over yet, waiting for one until `until` at the latest. `End`
    /// once the camera has gone, an error once it has failed; it is not asked again after either.
    fn next(&mut self, until: Instant) -> Result<Produced<I420Frame>, Error>;
}

/// The cameras there are, the one opened without a choice first. It opens no device.
pub fn list_cameras() -> Result<Vec<CameraInfo>, Error> {
    system::list_cameras()
}

/// Opens the camera `id`. `events` hears what follows, from the camera's threads.
pub fn open_camera(id: &str, events: impl Fn(CameraEvent) + Send + Sync + 'static) -> Result<Box<dyn Camera>, Error> {
    system::open_camera(id, events)
}

/// The longest a reader stays with the device at a time, and so the longest `OpenCamera::close`
/// waits for one.
const TURN: Duration = Duration::from_millis(20);

/// An open camera that several can hold: whoever opened it, and each source that sends its
/// pictures. A clone is the same camera.
///
/// The device closes with `close`, or else when the last of its holders goes, in that drop.
#[derive(Clone)]
pub struct OpenCamera {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// The device came back from a reader, or a picture did.
    changed: Condvar,
}

struct State {
    device: Device,
    /// True while a thread is dropping the camera outside `state` so concurrent `close()` calls
    /// still wait synchronously for teardown to complete.
    closing: bool,
    /// The last picture, for the readers beside the one that took it. Kept only while there are
    /// several, so that one alone gets a picture nobody else holds.
    newest: Option<Arc<I420Frame>>,
    /// Counts the pictures taken from the device.
    number: u64,
    readers: usize,
}

struct FinishClosing<'a>(&'a Shared);

impl Drop for FinishClosing<'_> {
    fn drop(&mut self) {
        self.0.lock().closing = false;
        self.0.changed.notify_all();
    }
}

/// Where the device is.
enum Device {
    Here(Box<dyn Camera>),
    /// With a reader that waits for its next picture.
    Reading,
    /// So too, and closed as soon as that reader comes back.
    Closing,
    /// Closed, with the reason if it failed.
    Ended(Option<String>),
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl OpenCamera {
    pub fn new(camera: Box<dyn Camera>) -> OpenCamera {
        let state = State { device: Device::Here(camera), closing: false, newest: None, number: 0, readers: 0 };
        OpenCamera { shared: Arc::new(Shared { state: Mutex::new(state), changed: Condvar::new() }) }
    }

    /// Closes the device, whoever still holds the camera: their next picture is the end. Closed when
    /// this returns, after `TURN` at most and what the device takes for it. Not to be called from
    /// the camera's own threads (its events), which the device may wait for.
    pub fn close(&self) {
        let camera = {
            let mut state = self.shared.lock();
            loop {
                match state.device {
                    Device::Here(_) => {
                        let Device::Here(camera) = std::mem::replace(&mut state.device, Device::Ended(None)) else {
                            unreachable!();
                        };
                        state.closing = true;
                        self.shared.changed.notify_all();
                        break Some(camera);
                    }
                    Device::Reading | Device::Closing => {
                        state.device = Device::Closing;
                        state = self.shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                    }
                    Device::Ended(_) => {
                        while state.closing {
                            state = self.shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                        }
                        break None;
                    }
                }
            }
        };
        if let Some(camera) = camera {
            let _finish = FinishClosing(&self.shared);
            drop(camera);
        }
    }

    /// The camera's pictures from now on. Each reader gets every picture, but for those a newer one
    /// replaced before it asked.
    pub fn pictures(&self) -> Pictures {
        let mut state = self.shared.lock();
        state.readers += 1;
        Pictures { seen: state.number, shared: self.shared.clone() }
    }
}

/// One reader of an open camera, which it holds.
pub struct Pictures {
    shared: Arc<Shared>,
    /// The number of the last picture it got.
    seen: u64,
}

/// The device while a reader waits in it. Dropped with the device still in it, by a panic there, it
/// ends the camera, which nobody would get back otherwise.
struct Turn<'a> {
    shared: &'a Shared,
    camera: Option<Box<dyn Camera>>,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if self.camera.take().is_some() {
            self.shared.lock().device = Device::Ended(Some("reading the camera panicked".into()));
            self.shared.changed.notify_all();
        }
    }
}

impl Pictures {
    /// Waits up to `wait` for the camera to end without pulling or decoding a picture.
    /// Returns `Ok(true)` once closed/ended, `Err` if it failed, `Ok(false)` on timeout.
    pub fn wait_ended(&self, wait: Duration) -> Result<bool, Error> {
        let mut state = self.shared.lock();
        let deadline = Instant::now() + wait;
        loop {
            match &state.device {
                Device::Ended(None) => return Ok(true),
                Device::Ended(Some(reason)) => return Err(Error::Media(reason.clone())),
                _ => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            state = self.shared.changed.wait_timeout(state, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// The next picture, waiting for one until `until` at the latest. `End` once the camera has gone
    /// or was closed, an error once it has failed.
    pub fn next(&mut self, until: Instant) -> Result<Produced<Arc<I420Frame>>, Error> {
        let shared = &*self.shared;
        let mut state = shared.lock();
        loop {
            match &state.device {
                Device::Ended(None) => return Ok(Produced::End),
                Device::Ended(Some(reason)) => return Err(Error::Media(reason.clone())),
                _ => {}
            }
            if state.number != self.seen
                && let Some(newest) = &state.newest
            {
                self.seen = state.number;
                return Ok(Produced::Frame(newest.clone()));
            }
            let now = Instant::now();
            if now >= until {
                return Ok(Produced::Idle);
            }
            // One reader at a time waits in the device, the others for what it brings back.
            let camera = match std::mem::replace(&mut state.device, Device::Reading) {
                Device::Here(camera) => camera,
                other => {
                    state.device = other;
                    state = shared.changed.wait_timeout(state, until - now).unwrap_or_else(PoisonError::into_inner).0;
                    continue;
                }
            };
            drop(state);
            let mut turn = Turn { shared, camera: Some(camera) };
            let produced = turn.camera.as_mut().map_or(Ok(Produced::End), |camera| camera.next(until.min(now + TURN)));
            state = shared.lock();
            // Extract any retired camera so its Drop runs outside `shared.state`.
            let (new_device, dropped_camera) = match (&state.device, &produced, turn.camera.take()) {
                (Device::Reading, Ok(Produced::Frame(_) | Produced::Idle), Some(camera)) => (Device::Here(camera), None),
                (Device::Reading, Err(error), camera) => (Device::Ended(Some(error.to_string())), camera),
                (_, _, camera) => (Device::Ended(None), camera),
            };
            state.device = new_device;
            if dropped_camera.is_some() {
                state.closing = true;
            }
            shared.changed.notify_all();
            if let (Device::Here(_), Ok(Produced::Frame(frame))) = (&state.device, produced) {
                let frame = Arc::new(frame);
                state.number += 1;
                self.seen = state.number;
                state.newest = (state.readers > 1).then(|| frame.clone());
                return Ok(Produced::Frame(frame));
            }
            if let Some(camera) = dropped_camera {
                drop(state);
                {
                    let _finish = FinishClosing(shared);
                    drop(camera);
                }
                state = shared.lock();
            }
        }
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.readers -= 1;
        if state.readers < 2 {
            state.newest = None;
        }
    }
}

/// Which mix of red, green and blue the luma is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
}

/// What a camera's samples stand for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    pub matrix: Matrix,
    /// 0 to 255, and not 16 to 235 (chroma 240).
    pub full_range: bool,
}

impl Colour {
    /// Of a camera that does not say: what the USB video class takes then.
    pub const UNSTATED: Colour = Colour { matrix: Matrix::Bt601, full_range: false };
    /// Of a JPEG (JFIF).
    pub const JPEG: Colour = Colour { matrix: Matrix::Bt601, full_range: true };
}

/// A camera's picture as it lies in memory. Each plane says its samples a line, U and V together
/// counting as two.
pub enum Samples<'a> {
    /// Y, U, Y, V: two bytes a pixel.
    Yuy2(Plane<'a>),
    Nv12 { y: Plane<'a>, uv: Plane<'a> },
    /// Y, U, V, a chroma sample for every 2x2 pixels.
    I420([Plane<'a>; 3]),
    /// Y, U, V, a chroma sample for every two pixels of each line.
    I422([Plane<'a>; 3]),
}

/// Makes the pictures that are sent of what a camera delivers.
#[derive(Default)]
pub struct FrameMaker {
    pool: PicturePool,
    lines: Lines,
}

/// Two lines taken apart, for the formats that have their samples mixed.
#[derive(Default)]
struct Lines {
    y: [Vec<u8>; 2],
    u: [Vec<u8>; 2],
    v: [Vec<u8>; 2],
    /// What each chroma sample adds to its two pixels' luma.
    tint: Vec<i32>,
}

impl FrameMaker {
    pub fn new() -> FrameMaker {
        FrameMaker::default()
    }

    /// `samples`, captured at `capture_time`, planar and in the colours that are sent. The last
    /// column or line of an odd size is left out. An error when a plane is shorter than its size.
    pub fn frame(&mut self, samples: &Samples, colour: Colour, capture_time: Instant) -> Result<I420Frame, Error> {
        let (y, pixels) = match samples {
            Samples::Yuy2(all) => (all, all.width / 2),
            Samples::Nv12 { y, .. } | Samples::I420([y, ..]) | Samples::I422([y, ..]) => (y, y.width),
        };
        let (width, height) = (pixels & !1, y.height & !1);
        whole(y, y.width, height)?;
        match samples {
            Samples::Yuy2(_) => {}
            Samples::Nv12 { uv, .. } => whole(uv, width, height / 2)?,
            Samples::I420([_, u, v]) => [u, v].into_iter().try_for_each(|plane| whole(plane, width / 2, height / 2))?,
            Samples::I422([_, u, v]) => [u, v].into_iter().try_for_each(|plane| whole(plane, width / 2, height))?,
        }
        let mut picture = I420::new(&self.pool, width as u32, height as u32)?;
        if colour == (Colour { matrix: Matrix::Bt709, full_range: false })
            && copy_bt709_limited_420(samples, &mut picture)
        {
            return Ok(I420Frame { picture, capture_time });
        }
        let weights = Weights::of(colour);
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the function's one requirement is a processor with AVX2, which was just detected.
            unsafe { convert_avx2(samples, &weights, &mut self.lines, &mut picture) };
            return Ok(I420Frame { picture, capture_time });
        }
        convert(samples, &weights, &mut self.lines, &mut picture);
        Ok(I420Frame { picture, capture_time })
    }
}

/// Copies BT.709 limited-range I420 or NV12 samples directly without matrix conversion.
fn copy_bt709_limited_420(samples: &Samples, to: &mut I420) -> bool {
    let width = to.width() as usize;
    let height = to.height() as usize;
    let [mut to_y, mut to_u, mut to_v] = to.planes_mut();
    match samples {
        Samples::I420([y, u, v]) => {
            for row in 0..height {
                to_y.line(row)[..width].copy_from_slice(&y.line(row)[..width]);
            }
            let (cw, ch) = (width / 2, height / 2);
            for row in 0..ch {
                to_u.line(row)[..cw].copy_from_slice(&u.line(row)[..cw]);
                to_v.line(row)[..cw].copy_from_slice(&v.line(row)[..cw]);
            }
            true
        }
        Samples::Nv12 { y, uv } => {
            for row in 0..height {
                to_y.line(row)[..width].copy_from_slice(&y.line(row)[..width]);
            }
            for row in 0..height / 2 {
                let src = &uv.line(row)[..width];
                let du = to_u.line(row);
                let dv = to_v.line(row);
                for (([u, v], du), dv) in src.as_chunks::<2>().0.iter().zip(du).zip(dv) {
                    *du = *u;
                    *dv = *v;
                }
            }
            true
        }
        Samples::Yuy2(_) | Samples::I422(_) => false,
    }
}

/// An error unless `plane` has `height` lines of `width` samples.
fn whole(plane: &Plane, width: usize, height: usize) -> Result<(), Error> {
    let needed = (width > 0 && height > 0 && plane.width >= width && plane.height >= height && plane.stride >= plane.width)
        .then(|| plane.stride.checked_mul(height - 1)?.checked_add(plane.width))
        .flatten();
    match needed {
        Some(needed) if plane.bytes.len() >= needed => Ok(()),
        _ => Err(Error::Media(format!(
            "a camera's plane of {}x{} in {} bytes, its lines {} apart, for one of {width}x{height}",
            plane.width,
            plane.height,
            plane.bytes.len(),
            plane.stride
        ))),
    }
}

/// Fractional bits of the weights.
const SHIFT: u32 = 14;
/// Chroma is worked out from the sum of two lines: a bit more to shift out.
const CHROMA_SHIFT: u32 = SHIFT + 1;

/// What the samples count for in those that are sent, in 1/16384. A grey stays one: its chroma,
/// 128, adds nothing to the luma.
struct Weights {
    /// Of Y, U and V in the luma, and what is added.
    y: [i32; 3],
    y_bias: i32,
    /// Of U and V in each chroma.
    u: [i32; 2],
    v: [i32; 2],
    u_bias: i32,
    v_bias: i32,
}

impl Weights {
    fn of(colour: Colour) -> Weights {
        // The parts of red and blue in the luma, theirs and BT.709's; green has the rest.
        let (red, blue) = match colour.matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
        };
        let (to_red, to_blue) = (0.2126, 0.0722);
        // The steps from black to white, and those of chroma from one end to the other.
        let (black, steps, chroma_steps) = if colour.full_range { (0.0, 255.0, 255.0) } else { (16.0, 219.0, 224.0) };

        // Red, green and blue less the luma, for one of each chroma (from -0.5 to 0.5).
        let (red_v, blue_u) = (2.0 * (1.0 - red), 2.0 * (1.0 - blue));
        let green = 1.0 - red - blue;
        let (green_u, green_v) = (-blue * blue_u / green, -red * red_v / green);
        // What that makes of BT.709's luma, and of its chroma: blue and red less that luma.
        let to_green = 1.0 - to_red - to_blue;
        let (luma_u, luma_v) = (to_green * green_u + to_blue * blue_u, to_red * red_v + to_green * green_v);
        let (u_scale, v_scale) = (2.0 * (1.0 - to_blue), 2.0 * (1.0 - to_red));

        let one = f64::from(1 << SHIFT);
        let fixed = |weight: f64| (weight * one).round() as i32;
        let (luma, tint, chroma) = (219.0 / steps, 219.0 / chroma_steps, 224.0 / chroma_steps);
        let y = [fixed(luma), fixed(luma_u * tint), fixed(luma_v * tint)];
        let u = [fixed((blue_u - luma_u) / u_scale * chroma), fixed(-luma_v / u_scale * chroma)];
        let v = [fixed(-luma_u / v_scale * chroma), fixed((red_v - luma_v) / v_scale * chroma)];
        let half = 1 << (SHIFT - 1);
        let chroma_bias = |weights: [i32; 2]| (128 << CHROMA_SHIFT) - 2 * 128 * (weights[0] + weights[1]) + (1 << (CHROMA_SHIFT - 1));
        Weights {
            y,
            y_bias: (16 << SHIFT) - fixed(luma * black) - 128 * (y[1] + y[2]) + half,
            u,
            v,
            u_bias: chroma_bias(u),
            v_bias: chroma_bias(v),
        }
    }
}

type TwoLines<'a> = [&'a [u8]; 2];

/// `convert`, as the compiler makes it for AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn convert_avx2(samples: &Samples, weights: &Weights, lines: &mut Lines, to: &mut I420) {
    convert(samples, weights, lines, to);
}

/// Writes `samples`, whose planes were checked, into `to`. Always inlined, so that there is a
/// version of it for AVX2.
#[inline(always)]
fn convert(samples: &Samples, weights: &Weights, lines: &mut Lines, to: &mut I420) {
    let (width, half) = (to.width() as usize, to.width() as usize / 2);
    let Lines { y: own_y, u: own_u, v: own_v, tint } = lines;
    own_y.iter_mut().for_each(|line| line.resize(width, 0));
    own_u.iter_mut().chain(own_v.iter_mut()).for_each(|line| line.resize(half, 0));
    tint.resize(half, 0);

    let [mut to_y, mut to_u, mut to_v] = to.planes_mut();
    for pair in 0..to_u.height {
        let (top, bottom) = (2 * pair, 2 * pair + 1);
        // The two lines of luma, and the chroma of each: the same one for 4:2:0.
        let (y, u, v): (TwoLines, TwoLines, TwoLines) = match samples {
            Samples::I420([y, u, v]) => ([y.line(top), y.line(bottom)], [u.line(pair); 2], [v.line(pair); 2]),
            Samples::I422([y, u, v]) => ([y.line(top), y.line(bottom)], [u.line(top), u.line(bottom)], [v.line(top), v.line(bottom)]),
            Samples::Nv12 { y, uv } => {
                for ((pixel, u), v) in uv.line(pair).as_chunks::<2>().0.iter().zip(&mut own_u[0]).zip(&mut own_v[0]) {
                    [*u, *v] = *pixel;
                }
                ([y.line(top), y.line(bottom)], [&own_u[0]; 2], [&own_v[0]; 2])
            }
            Samples::Yuy2(all) => {
                for (row, line) in [top, bottom].into_iter().enumerate() {
                    let pixels = all.line(line).as_chunks::<4>().0;
                    let luma = own_y[row].as_chunks_mut::<2>().0;
                    for (((pixels, y), u), v) in pixels.iter().zip(luma).zip(&mut own_u[row]).zip(&mut own_v[row]) {
                        [y[0], *u, y[1], *v] = *pixels;
                    }
                }
                (own_y.each_ref().map(|line| &line[..]), own_u.each_ref().map(|line| &line[..]), own_v.each_ref().map(|line| &line[..]))
            }
        };

        for row in 0..2 {
            for ((tint, &u), &v) in tint.iter_mut().zip(u[row]).zip(v[row]) {
                *tint = weights.y[1] * i32::from(u) + weights.y[2] * i32::from(v) + weights.y_bias;
            }
            let pixels = y[row].as_chunks::<2>().0;
            for ((to, y), &tint) in to_y.line(top + row).as_chunks_mut::<2>().0.iter_mut().zip(pixels).zip(&*tint) {
                *to = y.map(|y| ((weights.y[0] * i32::from(y) + tint) >> SHIFT).clamp(0, 255) as u8);
            }
        }
        let chroma = u[0].iter().zip(u[1]).zip(v[0].iter().zip(v[1]));
        for ((to_u, to_v), ((&u, &u_below), (&v, &v_below))) in to_u.line(pair).iter_mut().zip(to_v.line(pair)).zip(chroma) {
            let (u, v) = (i32::from(u) + i32::from(u_below), i32::from(v) + i32::from(v_below));
            *to_u = ((weights.u[0] * u + weights.u[1] * v + weights.u_bias) >> CHROMA_SHIFT).clamp(0, 255) as u8;
            *to_v = ((weights.v[0] * u + weights.v[1] * v + weights.v_bias) >> CHROMA_SHIFT).clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    };

    use super::*;

    /// A grey picture of `luma`, captured now.
    pub(crate) fn grey(size: (u32, u32), luma: u8) -> I420Frame {
        let mut picture = I420::new(&PicturePool::new(), size.0, size.1).unwrap();
        for (mut plane, value) in picture.planes_mut().into_iter().zip([luma, 128, 128]) {
            (0..plane.height).for_each(|y| plane.line(y).fill(value));
        }
        I420Frame { picture, capture_time: Instant::now() }
    }

    /// A device that hands over what a test gives it, and says when it is closed.
    pub(crate) struct Fed {
        pictures: Receiver<Result<Produced<I420Frame>, Error>>,
        open: Arc<AtomicBool>,
        /// How often it was asked for a picture.
        asked: Arc<AtomicUsize>,
    }

    /// The test's end of a `Fed` device.
    pub(crate) struct Feeder {
        pub(crate) pictures: Sender<Result<Produced<I420Frame>, Error>>,
        open: Arc<AtomicBool>,
        pub(crate) asked: Arc<AtomicUsize>,
    }

    impl Fed {
        pub(crate) fn open() -> (Feeder, OpenCamera) {
            let (pictures, fed) = channel();
            let (open, asked) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
            let camera = Fed { pictures: fed, open: open.clone(), asked: asked.clone() };
            (Feeder { pictures, open, asked }, OpenCamera::new(Box::new(camera)))
        }
    }

    impl Feeder {
        pub(crate) fn give(&self, frame: I420Frame) {
            self.pictures.send(Ok(Produced::Frame(frame))).unwrap();
        }

        pub(crate) fn is_open(&self) -> bool {
            self.open.load(Ordering::SeqCst)
        }

        /// Waits until somebody has asked the device for a picture once more.
        pub(crate) fn asked_again(&self) {
            let (before, deadline) = (self.asked.load(Ordering::SeqCst), soon());
            while self.asked.load(Ordering::SeqCst) == before {
                assert!(Instant::now() < deadline, "nobody asks for a picture");
                std::thread::yield_now();
            }
        }
    }

    impl Camera for Fed {
        fn next(&mut self, until: Instant) -> Result<Produced<I420Frame>, Error> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.pictures.recv_timeout(until.saturating_duration_since(Instant::now())).unwrap_or(Ok(Produced::Idle))
        }
    }

    impl Drop for Fed {
        fn drop(&mut self) {
            self.open.store(false, Ordering::SeqCst);
        }
    }

    /// Later than anything a test waits for takes.
    pub(crate) fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn luma(produced: Result<Produced<Arc<I420Frame>>, Error>) -> u8 {
        match produced {
            Ok(Produced::Frame(frame)) => frame.picture.planes()[0].line(0)[0],
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_device_closes_with_the_last_of_its_holders_whoever_that_is() {
        for reader_last in [false, true] {
            let (feeder, camera) = Fed::open();
            let (mut first, second, other) = (camera.pictures(), camera.pictures(), camera.clone());
            feeder.give(grey((16, 16), 1));
            assert_eq!(luma(first.next(soon())), 1);
            drop(first);
            drop(other);
            assert!(feeder.is_open());
            if reader_last {
                drop(camera);
                assert!(feeder.is_open());
                drop(second);
            } else {
                drop(second);
                assert!(feeder.is_open());
                drop(camera);
            }
            assert!(!feeder.is_open());
        }
    }

    #[test]
    fn a_camera_closed_while_a_reader_waits_in_it_is_closed_when_the_close_returns() {
        let (feeder, camera) = Fed::open();
        let (mut waiting, mut later) = (camera.pictures(), camera.pictures());
        std::thread::scope(|scope| {
            let reader = scope.spawn(move || waiting.next(soon()));
            feeder.asked_again();
            let began = Instant::now();
            camera.close();
            assert!(!feeder.is_open());
            assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
            assert!(matches!(reader.join().unwrap(), Ok(Produced::End)));
        });
        assert!(matches!(later.next(soon()), Ok(Produced::End)));
        assert!(matches!(camera.pictures().next(soon()), Ok(Produced::End)));
        camera.close();
    }

    #[test]
    fn close_drops_camera_outside_the_shared_state_lock() {
        struct LockAwareDrop {
            shared: Arc<Shared>,
            entered: Sender<()>,
            release: Receiver<()>,
            dropped_without_lock: Arc<AtomicBool>,
        }
        impl Camera for LockAwareDrop {
            fn next(&mut self, _until: Instant) -> Result<Produced<I420Frame>, Error> {
                Ok(Produced::Idle)
            }
        }
        impl Drop for LockAwareDrop {
            fn drop(&mut self) {
                let _ = self.entered.send(());
                let _ = self.release.recv();
                // Must be able to acquire shared.state while Camera::drop runs.
                if self.shared.state.try_lock().is_ok() {
                    self.dropped_without_lock.store(true, Ordering::SeqCst);
                }
            }
        }
        let (entered_tx, entered_rx) = channel();
        let (release_tx, release_rx) = channel();
        let dropped_without_lock = Arc::new(AtomicBool::new(false));
        let real_shared = Arc::new(Shared {
            state: Mutex::new(State { device: Device::Ended(None), closing: false, newest: None, number: 0, readers: 0 }),
            changed: Condvar::new(),
        });
        real_shared.lock().device = Device::Here(Box::new(LockAwareDrop {
            shared: real_shared.clone(),
            entered: entered_tx,
            release: release_rx,
            dropped_without_lock: dropped_without_lock.clone(),
        }));
        let camera = OpenCamera { shared: real_shared.clone() };
        std::thread::scope(|scope| {
            let closer_a = camera.clone();
            let t_a = scope.spawn(move || closer_a.close());
            entered_rx.recv().unwrap();
            // A concurrent close must still wait for Camera::drop to finish.
            let closer_b = camera.clone();
            let (b_done_tx, b_done_rx) = channel();
            let t_b = scope.spawn(move || {
                closer_b.close();
                let _ = b_done_tx.send(());
            });
            assert!(b_done_rx.recv_timeout(Duration::from_millis(50)).is_err(), "concurrent close must wait for drop to finish");
            release_tx.send(()).unwrap();
            t_a.join().unwrap();
            b_done_rx.recv_timeout(Duration::from_secs(2)).expect("concurrent close returns after drop");
            t_b.join().unwrap();
        });
        assert!(dropped_without_lock.load(Ordering::SeqCst), "shared.state lock must not be held while Camera::drop runs");
    }

    #[test]
    fn two_readers_get_every_picture_and_one_alone_gets_it_to_itself() {
        let (feeder, camera) = Fed::open();
        let (mut first, mut second) = (camera.pictures(), camera.pictures());
        for n in 0..4 {
            feeder.give(grey((16, 16), n));
            // Whichever asks first takes it from the device, the other gets the same.
            let (one, two) = if n % 2 == 0 { (&mut first, &mut second) } else { (&mut second, &mut first) };
            assert_eq!((luma(one.next(soon())), luma(two.next(soon()))), (n, n));
        }
        // Both waiting at once, as the sources of an old engine and a new one do.
        std::thread::scope(|scope| {
            let readers = [&mut first, &mut second].map(|reader| scope.spawn(|| luma(reader.next(soon()))));
            feeder.asked_again();
            feeder.give(grey((16, 16), 9));
            assert_eq!(readers.map(|reader| reader.join().unwrap()), [9, 9]);
        });
        // One that comes later does not start with an old picture.
        let late = Instant::now() + Duration::from_millis(5);
        assert!(matches!(camera.pictures().next(late), Ok(Produced::Idle)));
        drop(second);
        feeder.give(grey((16, 16), 5));
        let Ok(Produced::Frame(frame)) = first.next(soon()) else { panic!("no picture") };
        assert_eq!(Arc::strong_count(&frame), 1);
    }

    #[test]
    fn every_reader_hears_that_the_camera_went_or_failed_and_the_device_is_closed() {
        for failed in [false, true] {
            let (feeder, camera) = Fed::open();
            let mut readers = [camera.pictures(), camera.pictures()];
            feeder.pictures.send(if failed { Err(Error::Media("unplugged".into())) } else { Ok(Produced::End) }).unwrap();
            for reader in &mut readers {
                let end = reader.next(soon());
                assert!(if failed { matches!(&end, Err(error) if error.to_string() == "unplugged") } else { matches!(end, Ok(Produced::End)) }, "{end:?}");
                assert!(!feeder.is_open());
            }
        }
    }

    #[test]
    fn a_camera_that_panics_ends_for_everybody() {
        struct Panics;
        impl Camera for Panics {
            fn next(&mut self, _until: Instant) -> Result<Produced<I420Frame>, Error> {
                panic!("this test's camera panics")
            }
        }
        let camera = OpenCamera::new(Box::new(Panics));
        let (mut first, mut second) = (camera.pictures(), camera.pictures());
        assert!(std::thread::spawn(move || first.next(soon()).map(drop)).join().is_err());
        assert!(second.next(soon()).is_err());
        camera.close();
    }

    /// Y, U and V in BT.709 and limited range of what `yuv` stands for in `colour`, in floating
    /// point: through red, green and blue.
    pub(crate) fn exact([y, u, v]: [f64; 3], colour: Colour) -> [f64; 3] {
        let (y, u, v) = if colour.full_range {
            (y / 255.0, (u - 128.0) / 255.0, (v - 128.0) / 255.0)
        } else {
            ((y - 16.0) / 219.0, (u - 128.0) / 224.0, (v - 128.0) / 224.0)
        };
        let (kr, kb) = if colour.matrix == Matrix::Bt601 { (0.299, 0.114) } else { (0.2126, 0.0722) };
        let (r, b) = (y + 2.0 * (1.0 - kr) * v, y + 2.0 * (1.0 - kb) * u);
        let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let scaled = [16.0 + 219.0 * luma, 128.0 + 224.0 * (b - luma) / 1.8556, 128.0 + 224.0 * (r - luma) / 1.5748];
        scaled.map(|value| value.clamp(0.0, 255.0))
    }

    /// Pixels in groups of 2x2 of one colour each, all of `colours` one after the other over a
    /// picture 64 wide, in each of the formats, with bytes between the lines that belong to nobody.
    fn in_every_format(colours: &[[u8; 3]], test: impl Fn(&str, &Samples)) {
        const WIDTH: usize = 64;
        const STRIDE: usize = 2 * WIDTH + 6;
        let height = 2 * colours.len().div_ceil(WIDTH / 2);
        let at = |x: usize, y: usize| colours[(y / 2 * (WIDTH / 2) + x / 2) % colours.len()];
        // A plane of `width` by `height` samples.
        let filled = |width: usize, height: usize, sample: &dyn Fn(usize, usize) -> u8| -> Vec<u8> {
            (0..height).flat_map(|y| (0..STRIDE).map(move |x| if x < width { sample(x, y) } else { 0xee })).collect()
        };
        fn plane(width: usize, height: usize, bytes: &[u8]) -> Plane<'_> {
            Plane { width, height, stride: STRIDE, bytes }
        }
        let y = filled(WIDTH, height, &|x, y| at(x, y)[0]);
        let [u, v] = [1, 2].map(|c| filled(WIDTH / 2, height / 2, &|x, y| at(2 * x, 2 * y)[c]));
        let [u_tall, v_tall] = [1, 2].map(|c| filled(WIDTH / 2, height, &|x, y| at(2 * x, y)[c]));
        let uv = filled(WIDTH, height / 2, &|x, y| at(x, 2 * y)[1 + x % 2]);
        let mixed = filled(2 * WIDTH, height, &|x, y| at(x / 2, y)[[0, 1, 0, 2][x % 4]]);
        let luma = || plane(WIDTH, height, &y);
        test("I420", &Samples::I420([luma(), plane(WIDTH / 2, height / 2, &u), plane(WIDTH / 2, height / 2, &v)]));
        test("I422", &Samples::I422([luma(), plane(WIDTH / 2, height, &u_tall), plane(WIDTH / 2, height, &v_tall)]));
        test("NV12", &Samples::Nv12 { y: luma(), uv: plane(WIDTH, height / 2, &uv) });
        test("YUY2", &Samples::Yuy2(plane(2 * WIDTH, height, &mixed)));
    }

    const COLOURS: [Colour; 4] = [
        Colour::UNSTATED,
        Colour::JPEG,
        Colour { matrix: Matrix::Bt709, full_range: false },
        Colour { matrix: Matrix::Bt709, full_range: true },
    ];

    #[test]
    fn every_format_in_every_colour_is_within_a_unit_of_the_exact_bt_709_in_limited_range() {
        let steps = || (0..=255u8).step_by(15);
        let colours: Vec<[u8; 3]> = steps().flat_map(|y| steps().flat_map(move |u| steps().map(move |v| [y, u, v]))).collect();
        for colour in COLOURS {
            in_every_format(&colours, |format, samples| {
                let frame = FrameMaker::new().frame(samples, colour, Instant::now()).unwrap();
                let planes = frame.picture.planes();
                assert_eq!(planes[0].width, 64);
                for (n, yuv) in colours.iter().enumerate() {
                    let (x, y) = (n % 32, n / 32);
                    let wanted = exact(yuv.map(f64::from), colour);
                    let luma = [0, 1].map(|below| <[u8; 2]>::try_from(&planes[0].line(2 * y + below)[2 * x..2 * x + 2]).unwrap());
                    let is = luma.as_flattened().iter().map(|luma| (*luma, wanted[0])).chain([(planes[1].line(y)[x], wanted[1]), (planes[2].line(y)[x], wanted[2])]);
                    for (is, wanted) in is {
                        assert!((f64::from(is) - wanted).abs() <= 1.0, "{format} {colour:?} {yuv:?}: {is}, not {wanted}");
                    }
                }
            });
        }
    }

    #[test]
    fn what_is_in_the_colours_sent_already_stays_as_it_is() {
        let colours: Vec<[u8; 3]> = (0..=255u8).map(|n| [n, n.wrapping_mul(7), n.wrapping_mul(13)]).collect();
        in_every_format(&colours, |format, samples| {
            let frame = FrameMaker::new().frame(samples, COLOURS[2], Instant::now()).unwrap();
            let planes = frame.picture.planes();
            for (n, yuv) in colours.iter().enumerate() {
                let (x, y) = (n % 32, n / 32);
                assert_eq!([planes[0].line(2 * y)[2 * x], planes[1].line(y)[x], planes[2].line(y)[x]], *yuv, "{format}");
            }
        });
    }

    #[test]
    fn chroma_of_every_line_is_the_mean_of_two_and_colours_each_line_with_its_own() {
        let (y, u, v) = ([100; 8], [60, 60, 101, 101], [128; 4]);
        let plane = |width, bytes| Plane { width, height: 2, stride: width, bytes };
        let samples = Samples::I422([plane(4, &y), plane(2, &u), plane(2, &v)]);
        let same = FrameMaker::new().frame(&samples, COLOURS[2], Instant::now()).unwrap();
        assert_eq!((same.picture.planes()[1].line(0), same.picture.planes()[0].line(1)), (&[81, 81][..], &[100; 4][..]));
        let other = FrameMaker::new().frame(&samples, Colour::UNSTATED, Instant::now()).unwrap();
        for (line, u) in [(0, 60.0), (1, 101.0)] {
            let wanted = exact([100.0, u, 128.0], Colour::UNSTATED)[0];
            assert!((f64::from(other.picture.planes()[0].line(line)[0]) - wanted).abs() <= 1.0);
        }
    }

    #[test]
    fn a_plane_shorter_than_its_size_is_refused_and_an_odd_edge_left_out() {
        let bytes = [128; 64];
        let plane = |width, height, stride, length| Plane { width, height, stride, bytes: &bytes[..length] };
        let frame = |samples: &Samples| FrameMaker::new().frame(samples, Colour::UNSTATED, Instant::now());
        let small = || plane(3, 3, 3, 9);
        let odd = frame(&Samples::I420([plane(5, 5, 6, 29), small(), small()])).unwrap();
        assert_eq!((odd.picture.width(), odd.picture.height()), (4, 4));
        for refused in [
            Samples::I420([plane(4, 4, 4, 15), small(), small()]),
            Samples::I420([plane(4, 4, 3, 16), small(), small()]),
            Samples::I420([plane(4, 4, 4, 16), small(), plane(2, 1, 2, 2)]),
            Samples::I422([plane(4, 4, 4, 16), small(), small()]),
            Samples::Nv12 { y: plane(4, 4, 4, 16), uv: plane(2, 2, 2, 4) },
            Samples::Yuy2(plane(8, 4, 8, 31)),
            Samples::Yuy2(plane(2, 4, 8, 32)),
            Samples::Yuy2(plane(0, 0, 0, 0)),
        ] {
            assert!(frame(&refused).is_err());
        }
    }

    #[test]
    fn bt709_limited_nv12_and_i420_fast_path_is_bit_identical_to_matrix_conversion() {
        let bt709 = Colour { matrix: Matrix::Bt709, full_range: false };
        let weights = Weights::of(bt709);
        let (width, height) = (1280usize, 720usize);
        let y: Vec<u8> = (0..width * height).map(|i| (i.wrapping_mul(37)) as u8).collect();
        let u: Vec<u8> = (0..width * height / 4).map(|i| (i.wrapping_mul(17).wrapping_add(11)) as u8).collect();
        let v: Vec<u8> = (0..width * height / 4).map(|i| (i.wrapping_mul(29).wrapping_add(53)) as u8).collect();
        let uv: Vec<u8> = u.iter().zip(&v).flat_map(|(&u, &v)| [u, v]).collect();

        let i420 = Samples::I420([
            Plane { width, height, stride: width, bytes: &y },
            Plane { width: width / 2, height: height / 2, stride: width / 2, bytes: &u },
            Plane { width: width / 2, height: height / 2, stride: width / 2, bytes: &v },
        ]);
        let nv12 = Samples::Nv12 {
            y: Plane { width, height, stride: width, bytes: &y },
            uv: Plane { width, height: height / 2, stride: width, bytes: &uv },
        };

        let pool = PicturePool::new();
        for (name, samples) in [("I420", &i420), ("NV12", &nv12)] {
            let mut ref_pic = I420::new(&pool, width as u32, height as u32).unwrap();
            let mut fast_pic = I420::new(&pool, width as u32, height as u32).unwrap();
            let mut lines = Lines::default();
            let t0 = Instant::now();
            convert(samples, &weights, &mut lines, &mut ref_pic);
            let matrix_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let t1 = Instant::now();
            assert!(copy_bt709_limited_420(samples, &mut fast_pic));
            let fast_ms = t1.elapsed().as_secs_f64() * 1000.0;
            eprintln!("FrameMaker {name} 1280x720: matrix={matrix_ms:.3}ms fast={fast_ms:.3}ms");
            for (r, f) in ref_pic.planes().into_iter().zip(fast_pic.planes()) {
                for row in 0..r.height {
                    assert_eq!(f.line(row), r.line(row), "{name} row {row}");
                }
            }
        }
    }
}
