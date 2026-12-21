// The remote streams summed into one output: a gain and a mute per stream and one overall, every
// change ramped over 10 ms, streams faded in when added and out when removed, and a limiter
// that leaves anything under -3 dBFS as it is and bends louder sums softly under full scale.
// Audio of this end (the monitor) may be summed in before the overall gain, and each stream's
// audio as decoded can be observed before its gain (`pull_with`).
//
// Streams added on the bus (`add_on_bus`: the sound of streams, not voices) are summed apart,
// after their own gain and fade, and pass through the bus's one gain before they join the rest
// under the overall gain. The bus's gain moves in a straight line over a ramp its caller chooses
// (10 ms at least), and moves on with time whether or not a stream is on the bus.
//
// Nothing in `pull` allocates: a removed stream stays in its slot, silent, until
// `take_removed` hands it back to be dropped outside the audio thread.

use std::time::{Duration, Instant};

use crate::{CHANNELS, SAMPLE_RATE, stream::PlayoutStream};

/// Gain changes, mutes and the fades of added and removed streams take 10 ms.
const RAMP: usize = SAMPLE_RATE as usize / 100;
/// Samples per channel pulled from each stream at a time.
const CHUNK: usize = 1024;
/// Where the limiter's soft knee starts: -3 dBFS.
pub const LIMITER_THRESHOLD: f32 = 0.707_945_8;
/// How fast the limiter lets go once the sum is quieter again: 50 ms time constant.
const LIMITER_RELEASE_S: f32 = 0.05;
pub const MAX_GAIN: f32 = 2.0;

/// A gain moving to its target in a straight line over `RAMP` samples.
#[derive(Clone, Copy, Debug)]
struct Ramp {
    current: f32,
    target: f32,
    step: f32,
}

impl Ramp {
    fn at(value: f32) -> Self {
        Ramp {
            current: value,
            target: value,
            step: 0.0,
        }
    }

    fn set(&mut self, target: f32) {
        self.set_over(target, RAMP);
    }

    /// To `target` in a straight line from where it is, over `samples`.
    fn set_over(&mut self, target: f32, samples: usize) {
        self.target = target;
        self.step = (target - self.current).abs() / samples.max(1) as f32;
    }

    fn settled(&self) -> bool {
        self.current == self.target
    }

    /// Where it is `samples` on, without the samples between.
    fn advance(&mut self, samples: usize) {
        let moved = self.step * samples as f32;
        if (self.target - self.current).abs() <= moved {
            self.current = self.target;
        } else if self.target > self.current {
            self.current += moved;
        } else {
            self.current -= moved;
        }
    }

    fn next(&mut self) -> f32 {
        if self.current != self.target {
            if (self.target - self.current).abs() <= self.step {
                self.current = self.target;
            } else if self.target > self.current {
                self.current += self.step;
            } else {
                self.current -= self.step;
            }
        }
        self.current
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Present,
    /// Fading out; gone once its fade reaches zero.
    Leaving,
    Gone,
}

struct Entry {
    id: u64,
    stream: PlayoutStream,
    gain: f32,
    muted: bool,
    /// The stream's gain with its mute.
    level: Ramp,
    /// The fade in after adding and out after removing.
    fade: Ramp,
    presence: Presence,
    /// Summed through the bus's gain.
    bus: bool,
}

impl Entry {
    fn level_target(&self) -> f32 {
        if self.muted { 0.0 } else { self.gain }
    }

    /// Adds the stream's samples in `scratch` at its gain and fade into `into` (or writes them,
    /// when `first`, as the first sum there).
    fn sum_into(&mut self, scratch: &[f32], into: &mut [f32], first: bool) {
        if self.level.settled() && self.fade.settled() {
            let gain = self.level.current * self.fade.current;
            if first {
                into.iter_mut()
                    .zip(scratch.iter())
                    .for_each(|(o, s)| *o = s * gain);
            } else {
                into.iter_mut()
                    .zip(scratch.iter())
                    .for_each(|(o, s)| *o += s * gain);
            }
        } else {
            for (o, s) in into
                .as_chunks_mut::<CHANNELS>()
                .0
                .iter_mut()
                .zip(scratch.as_chunks::<CHANNELS>().0)
            {
                let gain = self.level.next() * self.fade.next();
                for c in 0..CHANNELS {
                    if first {
                        o[c] = s[c] * gain;
                    } else {
                        o[c] += s[c] * gain;
                    }
                }
            }
        }
    }
}

/// A gain held to 0 to 2; 1 for one that is not a number.
fn clamp_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, MAX_GAIN)
    } else {
        1.0
    }
}

/// A soft-knee peak limiter without look-ahead: the envelope follows a peak at once and lets go
/// over `LIMITER_RELEASE_S`. Under the threshold the gain is exactly 1.
struct Limiter {
    envelope: f32,
    release: f32,
}

impl Limiter {
    fn new() -> Self {
        Limiter {
            envelope: 0.0,
            release: (-1.0 / (LIMITER_RELEASE_S * SAMPLE_RATE as f32)).exp(),
        }
    }

    /// The output peak for an envelope above the threshold: the knee bends it toward 1 and
    /// never reaches it.
    fn curve(envelope: f32) -> f32 {
        let room = 1.0 - LIMITER_THRESHOLD;
        LIMITER_THRESHOLD + room * ((envelope - LIMITER_THRESHOLD) / room).tanh()
    }

    fn process(&mut self, samples: &mut [f32]) {
        for pair in samples.as_chunks_mut::<CHANNELS>().0.iter_mut() {
            let peak = pair.iter().fold(0f32, |peak, s| peak.max(s.abs()));
            self.envelope = peak.max(self.envelope * self.release);
            if self.envelope < 1e-9 {
                self.envelope = 0.0;
            }
            if self.envelope > LIMITER_THRESHOLD {
                let gain = Self::curve(self.envelope) / self.envelope;
                pair.iter_mut().for_each(|s| *s *= gain);
            }
        }
    }
}

/// Any number of remote streams into one 48 kHz stereo output.
pub struct Mixer {
    entries: Vec<Entry>,
    scratch: Box<[f32]>,
    /// The sum of the streams on the bus, before its gain.
    bus_sum: Box<[f32]>,
    bus: Ramp,
    master: Ramp,
    limiter: Limiter,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self::with_capacity(8)
    }

    /// Room for `streams` without growing (adding beyond it grows outside `pull`).
    pub fn with_capacity(streams: usize) -> Self {
        Mixer {
            entries: Vec::with_capacity(streams),
            scratch: vec![0.0; CHUNK * CHANNELS].into_boxed_slice(),
            bus_sum: vec![0.0; CHUNK * CHANNELS].into_boxed_slice(),
            bus: Ramp::at(1.0),
            master: Ramp::at(1.0),
            limiter: Limiter::new(),
        }
    }

    fn entry(&self, id: u64) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.id == id && entry.presence == Presence::Present)
    }

    fn entry_mut(&mut self, id: u64) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|entry| entry.id == id && entry.presence == Presence::Present)
    }

    /// Adds a stream under `id`, faded in. Hands it back when `id` is taken.
    pub fn add(&mut self, id: u64, stream: PlayoutStream) -> Result<(), Box<PlayoutStream>> {
        self.add_at(id, stream, 1.0, false)
    }

    /// As `add`, at `gain` (0 to 2, clamped) and muted or not from its first sample: the fade in
    /// rises to that level, never through another.
    pub fn add_at(
        &mut self,
        id: u64,
        stream: PlayoutStream,
        gain: f32,
        muted: bool,
    ) -> Result<(), Box<PlayoutStream>> {
        self.insert_entry(id, stream, gain, muted, false)
    }

    /// As `add_at`, on the bus: its sound passes through the bus's gain after its own.
    pub fn add_on_bus(
        &mut self,
        id: u64,
        stream: PlayoutStream,
        gain: f32,
        muted: bool,
    ) -> Result<(), Box<PlayoutStream>> {
        self.insert_entry(id, stream, gain, muted, true)
    }

    fn insert_entry(
        &mut self,
        id: u64,
        stream: PlayoutStream,
        gain: f32,
        muted: bool,
        bus: bool,
    ) -> Result<(), Box<PlayoutStream>> {
        if self.entry(id).is_some() {
            return Err(Box::new(stream));
        }
        let mut fade = Ramp::at(0.0);
        fade.set(1.0);
        let mut entry = Entry {
            id,
            stream,
            gain: clamp_gain(gain),
            muted,
            level: Ramp::at(1.0),
            fade,
            presence: Presence::Present,
            bus,
        };
        entry.level = Ramp::at(entry.level_target());
        self.entries.push(entry);
        Ok(())
    }

    /// Whether the stream under `id` is on the bus.
    pub fn on_bus(&self, id: u64) -> Option<bool> {
        self.entry(id).map(|entry| entry.bus)
    }

    /// Fades the stream out. Once silent it waits for `take_removed`.
    pub fn remove(&mut self, id: u64) -> bool {
        match self.entry_mut(id) {
            Some(entry) => {
                entry.presence = Presence::Leaving;
                entry.fade.set(0.0);
                true
            }
            None => false,
        }
    }

    /// A removed stream whose fade is over, to be dropped away from the audio thread.
    pub fn take_removed(&mut self) -> Option<(u64, PlayoutStream)> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.presence == Presence::Gone)?;
        let entry = self.entries.swap_remove(index);
        Some((entry.id, entry.stream))
    }

    /// Whether another stream fits without growing: a removed stream keeps its room until
    /// `take_removed` hands it back.
    pub fn has_room(&self) -> bool {
        self.entries.len() < self.entries.capacity()
    }

    pub fn contains(&self, id: u64) -> bool {
        self.entry(id).is_some()
    }

    pub fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.entries
            .iter()
            .filter(|entry| entry.presence == Presence::Present)
            .map(|entry| entry.id)
    }

    pub fn stream(&self, id: u64) -> Option<&PlayoutStream> {
        self.entry(id).map(|entry| &entry.stream)
    }

    pub fn stream_mut(&mut self, id: u64) -> Option<&mut PlayoutStream> {
        self.entry_mut(id).map(|entry| &mut entry.stream)
    }

    /// The stream's gain, 0 to 2 (clamped), reached over 10 ms.
    pub fn set_gain(&mut self, id: u64, gain: f32) -> bool {
        let Some(entry) = self.entry_mut(id) else {
            return false;
        };
        entry.gain = clamp_gain(gain);
        let target = entry.level_target();
        entry.level.set(target);
        true
    }

    pub fn set_muted(&mut self, id: u64, muted: bool) -> bool {
        let Some(entry) = self.entry_mut(id) else {
            return false;
        };
        entry.muted = muted;
        let target = entry.level_target();
        entry.level.set(target);
        true
    }

    /// The gain over the whole sum, 0 to 2 (clamped), reached over 10 ms.
    pub fn set_master_gain(&mut self, gain: f32) {
        self.master.set(clamp_gain(gain));
    }

    /// The bus's gain, 0 to 1 (clamped; 1 for one that is not a number), reached in a straight
    /// line from where it is now over `ramp` (10 ms at the least). It starts at 1.
    pub fn set_bus_gain(&mut self, gain: f32, ramp: Duration) {
        let gain = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let samples = ramp.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000;
        let samples = usize::try_from(samples).unwrap_or(usize::MAX).max(RAMP);
        self.bus.set_over(gain, samples);
    }

    /// The bus's gain now.
    pub fn bus_gain(&self) -> f32 {
        self.bus.current
    }

    /// Fills `out` (interleaved stereo, 48 kHz) with the sum of the streams, `play` being when its
    /// first sample plays and `now` when the pull happens on the clock the packets' arrival times
    /// were read from. Every stream is pulled, muted ones too, so their delay keeps up.
    pub fn pull(&mut self, out: &mut [f32], play: Instant, now: Instant) {
        self.pull_with(out, play, now, &[], &mut |_, _| {});
    }

    /// As `pull`, with two additions. `local` (interleaved stereo as long as `out`, or empty) is
    /// summed with the streams before the overall gain and the limiter: audio of this end, such as
    /// the microphone played back to its user. `observe` is handed each present stream's audio as
    /// decoded, before its gain, mute and fade, with the stream's id, in chunks of at most 1024
    /// frames: what a talking detector reads, so a stream's volume does not change what it finds.
    pub fn pull_with<F: FnMut(u64, &[f32])>(
        &mut self,
        out: &mut [f32],
        play: Instant,
        now: Instant,
        local: &[f32],
        observe: &mut F,
    ) {
        let frames = out.len() / CHANNELS;
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(CHUNK);
            let at = play + Duration::from_nanos(done as u64 * 1_000_000_000 / SAMPLE_RATE as u64);
            let range = done * CHANNELS..(done + n) * CHANNELS;
            let local = local.get(range.clone()).unwrap_or(&[]);
            self.mix_chunk(&mut out[range], at, now, local, observe);
            done += n;
        }
        out[frames * CHANNELS..].fill(0.0);
    }

    fn mix_chunk<F: FnMut(u64, &[f32])>(
        &mut self,
        out: &mut [f32],
        at: Instant,
        now: Instant,
        local: &[f32],
        observe: &mut F,
    ) {
        let scratch = &mut self.scratch[..out.len()];
        let bus_sum = &mut self.bus_sum[..out.len()];
        let mut first = true;
        let mut bus_first = true;
        for entry in &mut self.entries {
            if entry.presence == Presence::Gone {
                continue;
            }
            entry.stream.pull(scratch, at, now);
            if entry.presence == Presence::Present {
                observe(entry.id, scratch);
            }
            if entry.bus {
                entry.sum_into(scratch, bus_sum, bus_first);
                bus_first = false;
            } else {
                entry.sum_into(scratch, out, first);
                first = false;
            }
            if entry.presence == Presence::Leaving && entry.fade.current == 0.0 {
                entry.presence = Presence::Gone;
            }
        }
        if bus_first {
            // Nothing on the bus: its gain moves on all the same.
            self.bus.advance(out.len() / CHANNELS);
        } else if self.bus.settled() {
            let gain = self.bus.current;
            if first {
                out.iter_mut()
                    .zip(bus_sum.iter())
                    .for_each(|(o, s)| *o = s * gain);
            } else {
                out.iter_mut()
                    .zip(bus_sum.iter())
                    .for_each(|(o, s)| *o += s * gain);
            }
            first = false;
        } else {
            for (o, s) in out
                .as_chunks_mut::<CHANNELS>()
                .0
                .iter_mut()
                .zip(bus_sum.as_chunks::<CHANNELS>().0)
            {
                let gain = self.bus.next();
                for c in 0..CHANNELS {
                    if first {
                        o[c] = s[c] * gain;
                    } else {
                        o[c] += s[c] * gain;
                    }
                }
            }
            first = false;
        }
        if local.len() == out.len() {
            if first {
                out.copy_from_slice(local);
            } else {
                out.iter_mut().zip(local).for_each(|(o, l)| *o += l);
            }
        } else if first {
            out.fill(0.0);
        }
        if self.master.settled() {
            let gain = self.master.current;
            if gain != 1.0 {
                out.iter_mut().for_each(|s| *s *= gain);
            }
        } else {
            for pair in out.as_chunks_mut::<CHANNELS>().0.iter_mut() {
                let gain = self.master.next();
                pair.iter_mut().for_each(|s| *s *= gain);
            }
        }
        self.limiter.process(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ramp_reaches_its_target_in_10_ms_in_even_steps() {
        let mut ramp = Ramp::at(1.0);
        ramp.set(0.0);
        let values: Vec<f32> = (0..RAMP + 5).map(|_| ramp.next()).collect();
        assert!((values[RAMP / 2 - 1] - 0.5).abs() < 0.01);
        assert_eq!(values[RAMP - 1], 0.0);
        assert!(values.windows(2).all(|w| w[1] <= w[0]));
    }

    #[test]
    fn local_audio_is_summed_under_the_overall_gain_and_no_stream_is_observed_without_streams() {
        let mut mixer = Mixer::new();
        mixer.set_master_gain(0.5);
        let local: Vec<f32> = (0..2 * 2_000)
            .map(|i| if i % 2 == 0 { 0.2 } else { -0.2 })
            .collect();
        let mut out = vec![0f32; local.len()];
        let now = Instant::now();
        let mut observed = 0;
        mixer.pull_with(&mut out, now, now, &local, &mut |_, _| observed += 1);
        assert_eq!(observed, 0);
        // The overall gain ramps from 1 to 0.5 over 10 ms, then holds.
        assert!((out[0] - 0.2).abs() < 1e-3 && (out[1] + 0.2).abs() < 1e-3);
        assert!((out[2 * 1_000] - 0.1).abs() < 1e-6);
        // Without local audio, silence.
        mixer.pull(&mut out, now, now);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn the_limiter_curve_is_continuous_at_the_threshold_and_never_passes_full_scale() {
        assert!((Limiter::curve(LIMITER_THRESHOLD) - LIMITER_THRESHOLD).abs() < 1e-6);
        assert!(Limiter::curve(4.0) <= 1.0);
        assert!(Limiter::curve(1.0) > Limiter::curve(0.9));
    }
}
