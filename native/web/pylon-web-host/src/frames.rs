//! Pictures in the client's own memory, and when each is to be shown.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// The most pictures that wait to be shown: 200 ms of them at 60 a second.
const MOST_WAITING: usize = 12;
/// The most buffers kept to be used again.
const MOST_SPARE: usize = 3;

/// One picture of a page, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Four bytes a pixel: blue, green, red, and alpha, which the others are multiplied by. Rows
    /// follow each other with nothing between.
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The size asked for (`Surface::resize`) that this is a picture of, in CSS pixels. Draw it
    /// over that much of the window, whatever its own size: a large page is drawn at a lower scale.
    pub view: (u32, u32),
    /// When the page was drawn.
    pub painted_at: Instant,
    /// When it is to be shown, so that it goes with the page's sound: it is given out then, never
    /// before.
    pub present_at: Instant,
}

/// The pictures of one page that are not shown yet, and buffers for the next ones.
#[derive(Default)]
pub struct Frames {
    waiting: VecDeque<Frame>,
    /// The one to be shown now, until it is taken.
    due: Option<Frame>,
    spare: Vec<Vec<u8>>,
    /// Pictures that a later one took the place of before anybody had seen them.
    pub passed_over: u64,
}

impl Frames {
    /// A buffer, with whatever is in it.
    pub fn buffer(&mut self) -> Vec<u8> {
        self.spare.pop().unwrap_or_default()
    }

    pub fn give_back(&mut self, buffer: Vec<u8>) {
        if self.spare.len() < MOST_SPARE && buffer.capacity() > 0 {
            self.spare.push(buffer);
        }
    }

    /// Adds the newest picture. Whether there is one to show that was not there before.
    pub fn add(&mut self, frame: Frame, now: Instant) -> bool {
        self.waiting.push_back(frame);
        self.advance(now)
    }

    /// Lets the time pass. Returns true only when `due` transitions from empty to present, so
    /// callers are notified once until they take the frame.
    pub fn advance(&mut self, now: Instant) -> bool {
        let had_due = self.due.is_some();
        // The newest that is due: one before it, due later or not, is no longer wanted.
        let newest = self
            .waiting
            .iter()
            .rposition(|frame| frame.present_at <= now);
        let count = newest.map_or(0, |at| at + 1);
        // More than there is room for means that they come faster than they are due.
        let count = count.max(self.waiting.len().saturating_sub(MOST_WAITING));
        for _ in 0..count {
            let Some(frame) = self.waiting.pop_front() else {
                break;
            };
            if let Some(before) = self.due.replace(frame) {
                self.passed_over += 1;
                self.give_back(before.pixels);
            }
        }
        !had_due && self.due.is_some()
    }

    /// When the next one is due.
    pub fn next_due(&self) -> Option<Instant> {
        self.waiting.iter().map(|frame| frame.present_at).min()
    }

    pub fn take(&mut self) -> Option<Frame> {
        self.due.take()
    }

    /// Forgets every picture, as those of a size the page no longer has.
    pub fn clear(&mut self) {
        let old: Vec<_> = self.waiting.drain(..).chain(self.due.take()).collect();
        for frame in old {
            self.give_back(frame.pixels);
        }
    }

    /// Lets go of the spare buffers too.
    pub fn clear_all(&mut self) {
        self.clear();
        self.spare.clear();
    }
}

/// How late a page's sound is heard, from the moment the browser engine meant it to be: what its
/// pictures have to wait for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct SoundDelay {
    /// None while the page makes no sound.
    now: Option<Duration>,
}

/// More is not waited for: the pictures would pile up.
const MOST_DELAY: Duration = Duration::from_millis(200);

impl SoundDelay {
    /// Takes in one measurement. What the ring holds goes up and down with every packet, so the
    /// delay follows it slowly.
    pub fn measured(&mut self, delay: Duration) {
        let delay = delay.min(MOST_DELAY);
        self.now = Some(match self.now {
            Some(before) => (before * 31 + delay) / 32,
            None => delay,
        });
    }

    pub fn silent(&mut self) {
        self.now = None;
    }

    pub fn get(&self) -> Duration {
        self.now.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(start: Instant, painted: u64, delay: u64) -> Frame {
        let painted_at = start + Duration::from_millis(painted);
        Frame {
            pixels: vec![painted as u8; 4],
            width: 1,
            height: 1,
            view: (1, 1),
            painted_at,
            present_at: painted_at + Duration::from_millis(delay),
        }
    }

    #[test]
    fn a_picture_is_given_out_when_it_is_due_and_once() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut frames = Frames::default();
        assert!(!frames.add(frame(start, 0, 50), at(0)));
        assert!(!frames.add(frame(start, 16, 50), at(16)));
        assert_eq!(frames.take(), None);
        assert_eq!(frames.next_due(), Some(at(50)));
        assert!(!frames.advance(at(49)));
        assert!(frames.advance(at(50)));
        assert_eq!(frames.take().unwrap().painted_at, at(0));
        assert_eq!(frames.take(), None);
        assert!(frames.advance(at(70)));
        assert_eq!(frames.take().unwrap().painted_at, at(16));
        assert_eq!(frames.passed_over, 0);
    }

    #[test]
    fn a_slow_viewer_gets_the_newest() {
        let start = Instant::now();
        let mut frames = Frames::default();
        for painted in 0..5 {
            assert_eq!(
                frames.add(
                    frame(start, painted, 0),
                    start + Duration::from_millis(painted)
                ),
                painted == 0
            );
        }
        assert_eq!(frames.take().unwrap().pixels, [4; 4]);
        assert_eq!(frames.passed_over, 4);
        assert!(frames.add(frame(start, 5, 0), start + Duration::from_millis(5)));
    }

    #[test]
    fn pictures_stay_in_order_when_the_delay_goes_away() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut frames = Frames::default();
        assert!(!frames.add(frame(start, 0, 60), at(0)));
        // The sound has stopped: this one is due at once, and the one before it no more.
        assert!(frames.add(frame(start, 16, 0), at(16)));
        assert_eq!(frames.take().unwrap().painted_at, at(16));
        assert!(!frames.advance(at(100)));
    }

    #[test]
    fn no_more_wait_than_there_is_room_for() {
        let start = Instant::now();
        let mut frames = Frames::default();
        for painted in 0..100 {
            frames.add(frame(start, painted, 10_000), start);
        }
        assert_eq!(frames.waiting.len(), MOST_WAITING);
        assert!(frames.take().is_some());
        frames.clear_all();
        assert!(frames.next_due().is_none() && frames.spare.is_empty());
    }

    #[test]
    fn the_delay_follows_what_is_measured_slowly_and_has_an_end() {
        let ms = Duration::from_millis;
        let mut delay = SoundDelay::default();
        assert_eq!(delay.get(), ms(0));
        delay.measured(ms(50));
        assert_eq!(delay.get(), ms(50));
        delay.measured(ms(60));
        assert!(delay.get() > ms(50) && delay.get() < ms(51));
        for _ in 0..1000 {
            delay.measured(ms(5000));
        }
        assert!(delay.get() > ms(199) && delay.get() <= MOST_DELAY);
        delay.silent();
        assert_eq!(delay.get(), ms(0));
    }
}
