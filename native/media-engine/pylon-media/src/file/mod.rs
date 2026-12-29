// In-process playback of untrusted audio and video files in software. One thread ("pylon file")
// owns all FFmpeg objects and reads exclusively through the caller's `Bytes` implementation via a
// custom `AVIOContext` (no file paths, no URLs, no network protocols).

mod audio;
mod io;
mod player;
mod video;

#[cfg(test)]
mod tests;

use std::{
    io as std_io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// Random-access byte source for a file player.
#[allow(clippy::len_without_is_empty)]
pub trait Bytes: Send {
    /// Reads up to `buf.len()` bytes starting at byte offset `at`, returning how many were read
    /// (`0` at EOF).
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> std_io::Result<usize>;
    /// Total length of the source in bytes.
    fn len(&self) -> std_io::Result<u64>;
}

/// Sink for decoded stereo 48 kHz floating-point PCM and the playback clock derived from it.
pub trait SoundOut: Send {
    /// Queues interleaved stereo `f32` samples (`[L0, R0, ...]`) at 48,000 Hz, returning the
    /// number of `f32` samples accepted (up to `stereo_48k.len()`).
    fn push(&mut self, stereo_48k: &[f32]) -> usize;
    /// Total stereo frames (48,000 per second) played out by the sink so far.
    fn heard(&self) -> u64;
    /// Discards any queued samples not yet played.
    fn flush(&mut self);
    /// Tells the sink whether playback expects the output device to run.
    fn running(&self, on: bool);
}

/// A decoded video frame converted to tightly packed BGRA (4 bytes per pixel, `A = 255`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Events delivered by `FilePlayer` to its callback on the player thread.
#[derive(Debug)]
pub enum FileEvent {
    Opened { length: Option<Duration>, picture: Option<(u32, u32)>, sound: bool },
    First(Bgra),
    Picture(Bgra),
    At(Duration),
    Buffered(Duration),
    Waiting(bool),
    Ended,
    Failed(String),
}

pub(crate) struct Control {
    pub(crate) abort: Arc<AtomicBool>,
    pub(crate) state: Mutex<CommandState>,
    pub(crate) wake: Condvar,
}

#[derive(Default)]
pub(crate) struct CommandState {
    pub(crate) stop: bool,
    pub(crate) play: Option<bool>,
    pub(crate) seek: Option<Duration>,
    pub(crate) show_at: Option<Option<(u32, u32)>>,
}

/// Handle to a background file playback session. Dropping it aborts any in-flight FFmpeg I/O
/// immediately and joins the player thread.
pub struct FilePlayer {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

impl FilePlayer {
    /// Starts opening and decoding `bytes` on a dedicated low-priority thread named `"pylon file"`.
    pub fn open(bytes: Box<dyn Bytes>, sound: Box<dyn SoundOut>, told: impl Fn(FileEvent) + Send + 'static) -> FilePlayer {
        let control = Arc::new(Control {
            abort: Arc::new(AtomicBool::new(false)),
            state: Mutex::new(CommandState::default()),
            wake: Condvar::new(),
        });
        let worker_control = control.clone();
        let thread = thread::Builder::new()
            .name("pylon file".into())
            .spawn(move || player::run(bytes, sound, told, worker_control))
            .expect("spawn pylon file thread");
        FilePlayer { control, thread: Some(thread) }
    }

    /// Starts or resumes playback.
    pub fn play(&self) {
        self.update(|state| state.play = Some(true));
    }

    /// Pauses playback.
    pub fn pause(&self) {
        self.update(|state| state.play = Some(false));
    }

    /// Seeks to `to` (clamped to the media duration when known).
    pub fn seek(&self, to: Duration) {
        self.update(|state| state.seek = Some(to));
    }

    /// Sets the target bounding size in physical pixels for decoded video frames, or `None` to
    /// suppress picture scaling and emission while audio continues.
    pub fn show_at(&self, size: Option<(u32, u32)>) {
        let normalized = size.filter(|&(w, h)| w > 0 && h > 0);
        self.update(|state| state.show_at = Some(normalized));
    }

    fn update(&self, apply: impl FnOnce(&mut CommandState)) {
        if let Ok(mut state) = self.control.state.lock() {
            apply(&mut state);
            self.control.wake.notify_all();
        }
    }
}

impl Drop for FilePlayer {
    fn drop(&mut self) {
        self.control.abort.store(true, Ordering::Release);
        if let Ok(mut state) = self.control.state.lock() {
            state.stop = true;
            self.control.wake.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
