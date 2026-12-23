// A camera made of drawn pictures, for tests: no device.

use std::time::{Duration, Instant};

use super::{Camera, CameraEvent, I420Frame};
use crate::{
    Error,
    source::frame_time,
    video::{
        Produced,
        pattern::{PatternDrawing, PatternKind, check_pattern},
        software::{
            convert::Converter,
            picture::{I420, Packed, PackedFormat, PicturePool},
        },
    },
};

/// Opens a synthetic camera of 1280x720 at 30 pictures a second, as `open_camera` opens a real one.
pub fn open_synthetic(events: impl Fn(CameraEvent) + Send + Sync + 'static) -> Result<Box<dyn Camera>, Error> {
    let (width, height, fps) = (1280, 720, 30);
    let camera = SyntheticCamera::new(width, height, fps)?;
    events(CameraEvent::Ready { width, height, fps, format: "synthetic" });
    Ok(Box::new(camera))
}

/// Colour bars with a moving box, or a scrolling page, with a frame counter and a clock, each
/// picture on the clock of its rate from the opening on. One not asked for in its time is lost, as
/// a real camera's is.
pub struct SyntheticCamera {
    width: usize,
    height: usize,
    fps: u32,
    drawing: PatternDrawing,
    drawn: Vec<u8>,
    converter: Converter,
    pool: PicturePool,
    opened: Instant,
    /// The number of the next picture.
    next: u64,
}

impl SyntheticCamera {
    pub fn new(width: u32, height: u32, fps: u32) -> Result<SyntheticCamera, Error> {
        check_pattern(width, height, fps)?;
        let (width, height) = (width as usize, height as usize);
        Ok(SyntheticCamera {
            width,
            height,
            fps,
            drawing: PatternDrawing::new(width, height, fps, PatternKind::Screen),
            drawn: vec![0; width * 4 * height],
            converter: Converter::new(),
            pool: PicturePool::new(),
            opened: Instant::now(),
            next: 0,
        })
    }
}

impl Camera for SyntheticCamera {
    fn next(&mut self, until: Instant) -> Result<Produced<I420Frame>, Error> {
        let due = frame_time(self.opened, self.next, self.fps);
        let now = Instant::now();
        std::thread::sleep(due.min(until).saturating_duration_since(now));
        if due > until {
            return Ok(Produced::Idle);
        }
        // The newest there is by now.
        let since: Duration = self.opened.elapsed();
        let number = self.next.max((since.as_nanos() * u128::from(self.fps) / 1_000_000_000) as u64);
        self.next = number + 1;
        let capture_time = frame_time(self.opened, number, self.fps);
        let stride = self.width * 4;
        self.drawing.draw(number, capture_time, &mut self.drawn, stride);
        let drawn = Packed { width: self.width, height: self.height, format: PackedFormat::Bgrx, stride, bytes: &self.drawn };
        let mut picture = I420::new(&self.pool, self.width as u32, self.height as u32)?;
        self.converter.convert(&drawn, &mut picture)?;
        Ok(Produced::Frame(I420Frame { picture, capture_time }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn next(camera: &mut dyn Camera, within: Duration) -> Option<I420Frame> {
        match camera.next(Instant::now() + within).unwrap() {
            Produced::Frame(frame) => Some(frame),
            Produced::Idle => None,
            Produced::End => panic!("the camera ended"),
        }
    }

    #[test]
    fn it_opens_as_a_camera_of_720p_at_30_pictures_a_second() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let events = told.clone();
        let mut camera = open_synthetic(move |event| events.lock().unwrap().push(event)).unwrap();
        assert_eq!(*told.lock().unwrap(), [CameraEvent::Ready { width: 1280, height: 720, fps: 30, format: "synthetic" }]);
        let frame = next(&mut *camera, Duration::from_secs(5)).unwrap();
        assert_eq!((frame.picture.width(), frame.picture.height()), (1280, 720));
        // The first colour bar, grey at 75 %, and the second, yellow, in BT.709 and limited range.
        let planes = frame.picture.planes();
        for (x, wanted) in [(90, [180, 128, 128]), (274, [168, 44, 136])] {
            let is = [planes[0].line(300)[x], planes[1].line(150)[x / 2], planes[2].line(150)[x / 2]];
            assert!(is.iter().zip(wanted).all(|(&is, wanted): (&u8, u8)| is.abs_diff(wanted) <= 1), "{is:?}, not {wanted:?}");
        }
    }

    #[test]
    fn pictures_come_on_the_clock_of_their_rate_and_the_ones_not_asked_for_are_lost() {
        let mut camera = SyntheticCamera::new(320, 180, 20).unwrap();
        let interval = Duration::from_millis(50);
        let first = next(&mut camera, Duration::from_secs(5)).unwrap();
        let second = next(&mut camera, Duration::from_secs(5)).unwrap();
        let steps = |from: &I420Frame, to: &I420Frame| (to.capture_time - from.capture_time).as_nanos() / interval.as_nanos();
        assert!(steps(&first, &second) >= 1);
        assert_ne!(first.picture.planes()[0].bytes, second.picture.planes()[0].bytes);
        // Asked late, it gives the newest: less than an interval old, and nothing of the time between.
        std::thread::sleep(interval * 3);
        let asked = Instant::now();
        let late = next(&mut camera, Duration::from_secs(5)).unwrap();
        assert!(steps(&second, &late) >= 3);
        assert!(late.capture_time + interval > asked);

        // None before it is due.
        let mut slow = SyntheticCamera::new(320, 180, 1).unwrap();
        assert!(next(&mut slow, Duration::ZERO).is_some());
        assert!(next(&mut slow, Duration::ZERO).is_none());
    }
}
