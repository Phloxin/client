// The echo canceller's far-end reference on its way to the chain.
//
// By default (`own`) it is what this end plays, taken in the output's pull callback right after
// the mixer (`ReferenceTap`): folded to mono, gathered into 10 ms blocks, each with the time its
// first sample reaches the device, and pushed into a preallocated wait-free ring (rtrb). The
// callback adds no lock, allocation or system call; a block that finds the ring full is dropped
// and counted. With `loopback` the reference is an input opened on the output device's id
// instead: everything that device plays, other programs included (and on Windows after the
// endpoint's own processing), each block stamped with its capture time, which for a loopback is
// when it was played.
//
// The chain drains that ring before each microphone block and aligns the reference by the time
// stamps. Each time the output, the microphone or the loopback opens on a device after the
// start (a move to a new default, a reopen after a loss, a device chosen) the alignment starts
// afresh (`DeviceChanges`): what waits in the ring and in the chain was stamped for the devices
// before, and the drift between two clocks says nothing of the next pair.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use pylon_voice_capture::BLOCK;
use rtrb::{Consumer, Producer, RingBuffer};

/// Reference blocks between the output (or the loopback) and the processing: 640 ms.
pub const REFERENCE_RING: usize = 64;
/// A pull whose play time is further than this from where the last one ended starts a new block.
const CONTINUOUS: Duration = Duration::from_millis(2);

/// Where the far-end reference comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EchoReference {
    /// What this end plays, from its output callback.
    #[default]
    Own,
    /// An input on the output device: everything that device plays.
    Loopback,
}

/// One block of the far end and when it reaches the loudspeaker.
pub struct ReferenceBlock {
    pub samples: [f32; BLOCK],
    pub play_time: Instant,
}

/// The ring's two ends.
pub fn reference_ring() -> (Producer<ReferenceBlock>, Consumer<ReferenceBlock>) {
    RingBuffer::new(REFERENCE_RING)
}

/// Counts the times a device stream opened on a device after the start. Bumped on the streams'
/// event threads, read by the chain before each block.
#[derive(Clone, Default)]
pub struct DeviceChanges(Arc<AtomicU64>);

impl DeviceChanges {
    pub fn bump(&self) {
        self.0.fetch_add(1, Ordering::Release);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// Blocks the output side or the loopback could not hand over: the ring was full.
#[derive(Clone, Default)]
pub struct ReferenceDrops(Arc<AtomicU64>);

impl ReferenceDrops {
    pub fn count(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// The output callback's end: what the mixer made, as 10 ms mono blocks with their play times.
pub struct ReferenceTap {
    ring: Producer<ReferenceBlock>,
    block: [f32; BLOCK],
    fill: usize,
    /// When the block being gathered starts playing.
    start: Option<Instant>,
    drops: ReferenceDrops,
}

pub(crate) fn frames(n: usize) -> Duration {
    Duration::from_nanos(n as u64 * 1_000_000_000 / 48_000)
}

impl ReferenceTap {
    pub fn new(ring: Producer<ReferenceBlock>, drops: ReferenceDrops) -> Self {
        ReferenceTap {
            ring,
            block: [0.0; BLOCK],
            fill: 0,
            start: None,
            drops,
        }
    }

    /// One pull's output: interleaved stereo, its first frame reaching the device at `play_time`.
    pub fn take(&mut self, stereo: &[f32], play_time: Instant) {
        if let Some(start) = self.start {
            let expected = start + frames(self.fill);
            let off = if play_time > expected {
                play_time - expected
            } else {
                expected - play_time
            };
            if off > CONTINUOUS {
                // The output skipped or restarted: the half-gathered block is no one block.
                self.fill = 0;
            }
        }
        for (i, frame) in stereo.as_chunks::<2>().0.iter().enumerate() {
            if self.fill == 0 {
                self.start = Some(play_time + frames(i));
            }
            self.block[self.fill] = (frame[0] + frame[1]) * 0.5;
            self.fill += 1;
            if self.fill == BLOCK {
                self.fill = 0;
                self.push();
            }
        }
        if self.fill == 0 {
            // Where the next pull is expected to begin.
            self.start = Some(play_time + frames(stereo.len() / 2));
        }
    }

    fn push(&mut self) {
        let Some(play_time) = self.start else { return };
        if self
            .ring
            .push(ReferenceBlock {
                samples: self.block,
                play_time,
            })
            .is_err()
        {
            self.drops.count();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tap_gathers_any_pull_size_into_10_ms_blocks_stamped_with_their_play_time() {
        let (producer, mut consumer) = reference_ring();
        let drops = ReferenceDrops::default();
        let mut tap = ReferenceTap::new(producer, drops.clone());
        let t0 = Instant::now();
        // 256-frame pulls, contiguous: a block every 480 frames, its first sample's time.
        let mut at = 0usize;
        let mut stereo = vec![0f32; 512];
        for _ in 0..30 {
            for (i, frame) in stereo.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let v = (at + i) as f32;
                frame[0] = v;
                frame[1] = v + 2.0;
            }
            tap.take(&stereo, t0 + frames(at));
            at += 256;
        }
        let mut n = 0;
        while let Ok(block) = consumer.pop() {
            assert_eq!(
                block.samples[0],
                (n * BLOCK) as f32 + 1.0,
                "the mean of the two channels"
            );
            let expected = t0 + frames(n * BLOCK);
            let off = block.play_time.max(expected) - block.play_time.min(expected);
            assert!(off < Duration::from_micros(1), "{off:?}");
            n += 1;
        }
        assert_eq!(n, 30 * 256 / BLOCK);
        // A jump in the play times drops the half-gathered block and starts again from it.
        tap.take(&stereo, t0 + Duration::from_secs(5));
        tap.take(&stereo, t0 + Duration::from_secs(5) + frames(256));
        let block = consumer.pop().unwrap();
        assert_eq!(block.play_time, t0 + Duration::from_secs(5));
        // A full ring drops and counts.
        for _ in 0..REFERENCE_RING * 2 {
            tap.take(&vec![0f32; 2 * BLOCK], t0);
        }
        assert!(drops.get() > 0);
    }
}
