//! Test-tone backend: emits a 440Hz sine in the wire format, 10ms at a time, stamped with the
//! time it is due. Exists to exercise the exact same threading + delivery path as the real
//! backends (dedicated capture thread → callback).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::{CapturedPcm, CHANNELS, SAMPLE_RATE};

const CHUNK_MS: u64 = 10;
const CHUNK_SAMPLES_PER_CH: usize = SAMPLE_RATE as usize / 1000 * CHUNK_MS as usize;

pub fn spawn(stop_flag: Arc<AtomicBool>, mut emit: impl FnMut(CapturedPcm) + Send + 'static) -> thread::JoinHandle<()> {
  thread::spawn(move || {
    const FREQ: f32 = 440.0;
    const GAIN: f32 = 0.2;
    let mut phase: f32 = 0.0;
    let phase_step = std::f32::consts::TAU * FREQ / SAMPLE_RATE as f32;

    // Pace against wall clock, not cumulative sleeps, so drift doesn't build up.
    let start = Instant::now();
    let mut chunks_sent: u64 = 0;

    while !stop_flag.load(Ordering::SeqCst) {
      let mut samples = Vec::with_capacity(CHUNK_SAMPLES_PER_CH * CHANNELS);
      for _ in 0..CHUNK_SAMPLES_PER_CH {
        let sample = phase.sin() * GAIN;
        phase = (phase + phase_step) % std::f32::consts::TAU;
        for _ in 0..CHANNELS {
          samples.push(sample);
        }
      }
      let capture_time = start + Duration::from_millis(chunks_sent * CHUNK_MS);
      emit(CapturedPcm { samples, capture_time });
      chunks_sent += 1;

      let next_due = start + Duration::from_millis(chunks_sent * CHUNK_MS);
      if let Some(wait) = next_due.checked_duration_since(Instant::now()) {
        thread::sleep(wait);
      }
    }
  })
}
