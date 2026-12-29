//! The thread that keeps time for all pages: it moves their sound on to the client's mixer and gives
//! each picture out when it is due. It sleeps while there is neither.

use std::{
    sync::{
        Condvar, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use pylon_voice_audio::program::{HELD_FILL, ProgramFeed, SAMPLE_RATE};
use pylon_web_ipc::{clock, sound::SoundReader};

use crate::{frames::SoundDelay, surface::Shared};

/// How often a page that makes sound is looked at. Its packets are 10 ms long.
const EVERY: Duration = Duration::from_millis(3);

/// A page's sound on its way to the mixer.
pub struct SoundPath {
    reader: SoundReader,
    feed: ProgramFeed,
    /// The engine says that the page makes sound.
    on: bool,
    packet: Vec<f32>,
}

impl SoundPath {
    pub fn new(reader: SoundReader, feed: ProgramFeed) -> Self {
        feed.hold_fill(Some(HELD_FILL));
        Self {
            reader,
            feed,
            on: false,
            packet: Vec::new(),
        }
    }

    pub fn set_on(&mut self, on: bool, delay: &mut SoundDelay) {
        if self.on == on {
            return;
        }
        if !on {
            // What is there still belongs to what was playing.
            self.move_on(Duration::ZERO, delay);
            delay.silent();
        }
        self.on = on;
        self.feed.set_running(on);
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Moves everything that is there on, and measures how late it is heard. `output` is the output
    /// device's own delay.
    fn move_on(&mut self, output: Duration, delay: &mut SoundDelay) {
        while let Some(at_us) = self.reader.read(&mut self.packet) {
            if !self.on {
                continue;
            }
            let pushed = self.feed.push(&self.packet);
            if pushed < self.packet.len() {
                // Nothing takes it: there is no output, so there is nothing to wait for.
                delay.silent();
                continue;
            }
            let frames = (self.packet.len() / 2) as u64;
            // Silent until it holds what it is to hold, so the first is heard no sooner than that.
            let held = HELD_FILL.as_millis() as u64 * u64::from(SAMPLE_RATE) / 1000;
            let fill = self.feed.figures().fill;
            let fill = if delay.get().is_zero() {
                fill.max(held)
            } else {
                fill
            };
            let ahead = fill.saturating_sub(frames) * 1_000_000 / u64::from(SAMPLE_RATE);
            delay.measured(clock::since(at_us) + Duration::from_micros(ahead) + output);
        }
    }
}

/// What the pump and those who wake it share.
#[derive(Default)]
pub struct Pump {
    state: Mutex<State>,
    wake: Condvar,
    /// The output device's own delay, in microseconds.
    output_us: AtomicU64,
}

#[derive(Default)]
struct State {
    surfaces: Vec<Weak<Shared>>,
    /// Something changed since the pump last looked.
    news: bool,
    end: bool,
}

impl Pump {
    pub fn add(&self, surface: Weak<Shared>) {
        let mut state = self.state.lock().unwrap();
        state.surfaces.retain(|surface| surface.strong_count() > 0);
        state.surfaces.push(surface);
    }

    /// A page began to make sound, or a picture has to wait.
    pub fn wake(&self) {
        self.state.lock().unwrap().news = true;
        self.wake.notify_one();
    }

    pub fn end(&self) {
        self.state.lock().unwrap().end = true;
        self.wake.notify_one();
    }

    pub fn set_output_delay(&self, delay: Duration) {
        let us = delay.as_micros().min(10_000_000) as u64;
        self.output_us.store(us, Ordering::Relaxed);
    }

    pub fn run(&self) {
        loop {
            let surfaces: Vec<_> = {
                let mut state = self.state.lock().unwrap();
                if state.end {
                    return;
                }
                state.news = false;
                state.surfaces.iter().filter_map(Weak::upgrade).collect()
            };
            let output = Duration::from_micros(self.output_us.load(Ordering::Relaxed));
            let mut next: Option<Instant> = None;
            for surface in &surfaces {
                if let Some(due) = surface.keep_time(output) {
                    next = Some(next.map_or(due, |before| before.min(due)));
                }
            }
            drop(surfaces);
            if let Some(next) = next {
                // A sleep is exact to a millisecond on both systems; a wait for news is not on
                // Windows. Nothing that could come meanwhile is more urgent than `EVERY`.
                let wait = next.saturating_duration_since(Instant::now());
                std::thread::sleep(wait.min(EVERY));
                continue;
            }
            let mut state = self.state.lock().unwrap();
            while !state.news && !state.end {
                state = self.wake.wait(state).unwrap();
            }
        }
    }
}

/// When a page has to be looked at again: soon while it makes sound, and when its next picture is
/// due.
pub fn next_look(sounding: bool, due: Option<Instant>) -> Option<Instant> {
    let sound = sounding.then(|| Instant::now() + EVERY);
    sound.into_iter().chain(due).min()
}

impl SoundPath {
    pub fn keep_time(&mut self, output: Duration, delay: &mut SoundDelay) {
        self.move_on(output, delay);
    }

    pub fn figures(&self) -> pylon_voice_audio::program::ProgramFigures {
        self.feed.figures()
    }
}
