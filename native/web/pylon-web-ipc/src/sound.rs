//! Sound from the helper to the client: a ring of packets in shared memory, each with the moment
//! the browser engine meant it to be heard. One thread writes and one reads; neither waits. Always stereo
//! at 48 kHz.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use crate::memory::SharedMemory;

/// 48 kHz stereo is what the client mixes, and what the helper asks the engine for.
pub const RATE: u32 = 48_000;
/// What the helper asks for at a time: 10 ms.
pub const PACKET_FRAMES: usize = 480;
/// The most frames a packet takes; more are split.
const MOST_FRAMES: usize = 1024;
/// 320 ms of the usual packets: far more than the client is ever behind.
const PACKETS: u64 = 32;
/// Time, number of frames, and the samples.
const PACKET_LEN: usize = 16 + MOST_FRAMES * 8;
const HEAD: usize = 4096;

pub const MEMORY_LEN: usize = HEAD + PACKETS as usize * PACKET_LEN;

/// How many packets were written and how many read, each written by one side only.
struct Counts {
    written: AtomicU64,
    /// Apart, so that the two sides do not fight over a cache line.
    _apart: [u64; 15],
    read: AtomicU64,
}

fn counts(memory: &SharedMemory) -> &Counts {
    assert!(memory.len() >= MEMORY_LEN);
    // SAFETY: the memory is large enough, aligned to a page, and lives as long as the reference.
    // Both processes reach the counts only as atomics, and any value is a valid one.
    unsafe { &*memory.base().cast::<Counts>() }
}

fn packet(memory: &SharedMemory, number: u64) -> *mut u8 {
    // SAFETY: below `MEMORY_LEN`, which `counts` has checked the memory to have.
    unsafe {
        memory
            .base()
            .add(HEAD + (number % PACKETS) as usize * PACKET_LEN)
    }
}

/// The helper's end.
pub struct SoundWriter {
    memory: SharedMemory,
    lost: u64,
}

impl SoundWriter {
    /// None when the memory is too small.
    pub fn new(memory: SharedMemory) -> Option<Self> {
        (memory.len() >= MEMORY_LEN).then_some(Self { memory, lost: 0 })
    }

    /// Puts in what the engine meant to be heard at `at_us`. What there is no room for is lost.
    pub fn write(&mut self, left: &[f32], right: &[f32], at_us: u64) {
        let parts = left.chunks(MOST_FRAMES).zip(right.chunks(MOST_FRAMES));
        let mut offset_frames = 0u64;
        for (left, right) in parts {
            let frames = left.len().min(right.len());
            let chunk_at_us = at_us.saturating_add(offset_frames * 1_000_000 / u64::from(RATE));
            offset_frames += frames as u64;
            let counts = counts(&self.memory);
            let number = counts.written.load(Ordering::Relaxed);
            if number.wrapping_sub(counts.read.load(Ordering::Acquire)) >= PACKETS {
                self.lost += 1;
                continue;
            }
            let to = packet(&self.memory, number);
            // SAFETY: inside this packet, which the reader leaves alone until the count is raised,
            // and aligned: packets start at a multiple of 8 and samples 16 bytes in.
            unsafe {
                to.cast::<u64>().write(chunk_at_us);
                to.add(8).cast::<u64>().write(frames as u64);
                let samples = to.add(16).cast::<[f32; 2]>();
                for (i, frame) in left.iter().zip(right).enumerate() {
                    samples.add(i).write([*frame.0, *frame.1]);
                }
            }
            counts
                .written
                .store(number.wrapping_add(1), Ordering::Release);
        }
    }

    /// Packets there was no room for.
    pub fn lost(&self) -> u64 {
        self.lost
    }
}

/// The client's end.
pub struct SoundReader {
    memory: Arc<SharedMemory>,
}

impl SoundReader {
    pub fn new() -> std::io::Result<Self> {
        let memory = Arc::new(SharedMemory::new(MEMORY_LEN)?);
        Ok(Self { memory })
    }

    pub fn memory(&self) -> &Arc<SharedMemory> {
        &self.memory
    }

    /// Takes the oldest packet, as interleaved stereo, into `out`, which then has it and nothing
    /// else. The moment it was meant to be heard, or None when there is none. A sample that is no number
    /// is silence, and one beyond full scale is cut to it.
    pub fn read(&mut self, out: &mut Vec<f32>) -> Option<u64> {
        out.clear();
        let counts = counts(&self.memory);
        let written = counts.written.load(Ordering::Acquire);
        let mut number = counts.read.load(Ordering::Relaxed);
        let waiting = written.wrapping_sub(number);
        if waiting == 0 {
            return None;
        }
        if waiting > PACKETS {
            // Nothing the helper's own code does: start over at what it says is the newest.
            number = written.wrapping_sub(1);
        }
        let from = packet(&self.memory, number);
        // SAFETY: inside this packet, aligned as in `write`. The samples are read one by one from a
        // raw pointer, so a helper that breaks the rules and writes now makes wrong sound and
        // nothing worse, as any bits are a number or not one.
        let at_us = unsafe {
            let at_us = from.cast::<u64>().read();
            let frames = from.add(8).cast::<u64>().read().min(MOST_FRAMES as u64) as usize;
            let samples = from.add(16).cast::<f32>();
            out.extend((0..frames * 2).map(|i| {
                let sample = samples.add(i).read();
                if sample.is_finite() {
                    sample.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            }));
            at_us
        };
        counts.read.store(number.wrapping_add(1), Ordering::Release);
        Some(at_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends() -> (SoundWriter, SoundReader) {
        let reader = SoundReader::new().unwrap();
        let handle = reader.memory().handle().try_clone().unwrap();
        let other = SharedMemory::from_handle(handle, MEMORY_LEN).unwrap();
        (SoundWriter::new(other).unwrap(), reader)
    }

    #[test]
    fn sound_comes_out_as_it_went_in_with_its_times() {
        let (mut writer, mut reader) = ends();
        let mut out = Vec::new();
        assert_eq!(reader.read(&mut out), None);
        for turn in 0..200u64 {
            let left: Vec<f32> = (0..PACKET_FRAMES).map(|i| i as f32 / 1000.0).collect();
            let right = vec![turn as f32 / 1000.0; PACKET_FRAMES];
            writer.write(&left, &right, turn * 10_000);
            assert_eq!(reader.read(&mut out), Some(turn * 10_000));
            assert_eq!(out.len(), PACKET_FRAMES * 2);
            assert_eq!((out[14], out[15]), (0.007, turn as f32 / 1000.0));
            assert_eq!(reader.read(&mut out), None);
        }
        assert_eq!(writer.lost(), 0);
    }

    #[test]
    fn a_client_that_stands_still_loses_the_newest_and_goes_on() {
        let (mut writer, mut reader) = ends();
        for turn in 0..PACKETS + 5 {
            writer.write(&[0.5; 10], &[0.5; 10], turn);
        }
        assert_eq!(writer.lost(), 5);
        let mut out = Vec::new();
        for turn in 0..PACKETS {
            assert_eq!(reader.read(&mut out), Some(turn));
        }
        assert_eq!(reader.read(&mut out), None);
        writer.write(&[0.5; 10], &[0.5; 10], 99);
        assert_eq!(reader.read(&mut out), Some(99));
    }

    #[test]
    fn a_large_packet_is_split_with_advancing_times() {
        let (mut writer, mut reader) = ends();
        writer.write(&[0.1; 2500], &[0.2; 2500], 5);
        let mut out = Vec::new();
        let mut chunks = Vec::new();
        while let Some(at_us) = reader.read(&mut out) {
            chunks.push((at_us, out.len() / 2));
        }
        assert_eq!(
            chunks,
            [
                (5, MOST_FRAMES),
                (
                    5 + MOST_FRAMES as u64 * 1_000_000 / u64::from(RATE),
                    MOST_FRAMES
                ),
                (
                    5 + (MOST_FRAMES as u64 * 2) * 1_000_000 / u64::from(RATE),
                    2500 - MOST_FRAMES * 2
                ),
            ]
        );
    }

    #[test]
    fn nothing_the_other_side_writes_gets_past_full_scale_or_the_memory() {
        let (mut writer, mut reader) = ends();
        let wild = [f32::NAN, f32::INFINITY, -7.0, 0.25];
        writer.write(&wild, &wild, 1);
        // SAFETY: inside the memory; both ends are on this thread.
        unsafe {
            let first = packet(reader.memory(), 0);
            first.add(8).cast::<u64>().write(u64::MAX);
        }
        let mut out = Vec::new();
        assert_eq!(reader.read(&mut out), Some(1));
        assert_eq!(out.len(), MOST_FRAMES * 2);
        assert_eq!(out[..8], [0.0, 0.0, 0.0, 0.0, -1.0, -1.0, 0.25, 0.25]);
        counts(reader.memory())
            .written
            .store(1 << 60, Ordering::Release);
        assert!(reader.read(&mut out).is_some());
        assert_eq!(reader.read(&mut out), None);
    }

    #[test]
    fn two_threads_lose_and_mix_nothing_while_the_reader_keeps_up() {
        let (mut writer, mut reader) = ends();
        let writing = std::thread::spawn(move || {
            for turn in 0..20_000u64 {
                let value = (turn % 1000) as f32 / 1000.0;
                while counts(&writer.memory).written.load(Ordering::Relaxed)
                    - counts(&writer.memory).read.load(Ordering::Relaxed)
                    >= PACKETS
                {
                    std::hint::spin_loop();
                }
                writer.write(&[value; PACKET_FRAMES], &[value; PACKET_FRAMES], turn);
            }
        });
        let mut out = Vec::new();
        for turn in 0..20_000u64 {
            let at = loop {
                if let Some(at) = reader.read(&mut out) {
                    break at;
                }
                std::hint::spin_loop();
            };
            assert_eq!(at, turn);
            let value = (turn % 1000) as f32 / 1000.0;
            assert!(out.len() == PACKET_FRAMES * 2 && out.iter().all(|s| *s == value));
        }
        writing.join().unwrap();
    }
}
