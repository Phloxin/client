// One decoded picture as the decoder hands it on, and what describes it.

use std::time::{Duration, Instant, SystemTime};

pub use pylon_video_output::{BufferKey, ColorDescription, Rect};
use pylon_video_output::Picture;

use super::Surface;
use crate::SinkId;

/// One decoded picture: always a GPU surface of the sink's pool, never memory.
#[derive(Debug)]
pub struct DecodedFrame {
    pub sink: SinkId,
    pub surface: Surface,
    /// The surface's coded size, and the picture's part of it.
    pub width: u32,
    pub height: u32,
    pub visible: Rect,
    pub color: ColorDescription,
    pub key: bool,
    pub rtp_time: u32,
    pub capture_time: Option<SystemTime>,
    /// The picture's first packet's arrival (from `ReceivedFrame`), and when decoding ended: when
    /// the surface was ready, the GPU's work on it (a hardware decode, or the upload of a software
    /// picture) finished. A hardware decoder returns long before that (about 0.1 ms after the
    /// picture went in, against 2 to 7 ms of decoding on the GPU at 1080p and 1440p).
    pub arrival: Instant,
    pub decoded: Instant,
    /// Decode time, from the picture's first packet fed to the surface ready: an upload into the
    /// surface and the wait for the GPU included.
    pub decode_time: Duration,
}

/// What an output reads of the picture; dropping it gives its surface lease back.
impl Picture for DecodedFrame {
    fn sink(&self) -> SinkId {
        self.sink
    }

    fn buffer_key(&self) -> BufferKey {
        self.surface.buffer_key()
    }

    fn coded_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn visible(&self) -> Rect {
        self.visible
    }

    fn color(&self) -> ColorDescription {
        self.color
    }

    fn key(&self) -> bool {
        self.key
    }

    fn rtp_time(&self) -> u32 {
        self.rtp_time
    }

    fn capture_time(&self) -> Option<SystemTime> {
        self.capture_time
    }

    fn arrival(&self) -> Instant {
        self.arrival
    }

    fn decoded(&self) -> Instant {
        self.decoded
    }

    fn decode_time(&self) -> Duration {
        self.decode_time
    }
}
#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    #[test]
    fn a_picture_sent_to_another_thread_gives_its_surface_back_there() {
        let out = Arc::new(AtomicUsize::new(0));
        let now = Instant::now();
        let picture = DecodedFrame {
            sink: SinkId(3),
            surface: Surface::empty(1, 1920, 1088, Some(out.clone())),
            width: 1920,
            height: 1088,
            visible: Rect { x: 0, y: 0, width: 1920, height: 1080 },
            color: ColorDescription { primaries: 1, transfer: 1, matrix: 1, full_range: false },
            key: true,
            rtp_time: 90_000,
            capture_time: None,
            arrival: now,
            decoded: now,
            decode_time: Duration::from_millis(4),
        };
        let (send, receive) = std::sync::mpsc::sync_channel(2);
        let taker = std::thread::spawn(move || {
            let picture: DecodedFrame = receive.recv().unwrap();
            assert_eq!(picture.surface.id(), 1);
        });
        send.send(picture).unwrap();
        taker.join().unwrap();
        assert_eq!(out.load(Ordering::Acquire), 0);
    }
}
