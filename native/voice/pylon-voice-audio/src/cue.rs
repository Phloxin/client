// A short sound held in memory, which the speaker's pull callback mixes into what it plays.
//
// It is added after the mixer has made the call's sound, so neither the output volume nor deafen
// nor the limiter acts on it, and before the echo canceller's reference is taken, so the canceller
// knows of it. Only the sum is held to full scale.
//
// A clip crosses to the audio thread as an `Arc` through a preallocated wait-free ring (rtrb), and
// comes back through another once it has played, was started again, was cut for a newer one or came
// too late: the audio thread copies no clip and frees none. The sender counts the clips that are out, never more than
// the ring back holds, so the way back always has room.
//
// A clip that could not start within `LATE` of being asked for (no output ran) is not played any
// more, and one the output left off in the middle of for longer than that is not taken up again: a
// sound that says what just happened says something wrong later.

use std::{
    array,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use rtrb::{Consumer, Producer, RingBuffer};

/// A sound's samples: one channel at 48 kHz, played on both sides. The same `Arc` is the same
/// sound: played again while it plays, it starts again.
pub type CueClip = Arc<[f32]>;

/// The most clips that play at once. One more takes the place of the one that has played longest:
/// what happened now matters more than the tail of what happened before.
pub const MAX_CUES: usize = 4;
/// Clips out at once: waiting for the callback, playing, and on their way back.
const CUE_SLOTS: usize = 4 * MAX_CUES;
/// How long after it was asked for a clip may still start, and how long after it was last heard one
/// may go on.
const LATE: Duration = Duration::from_secs(2);
/// Linear fade-out length when a playing clip is cut or started over: 3 ms at 48 kHz.
pub(crate) const CUT_FADE_SAMPLES: usize = 144;

/// One clip on its way to the audio thread.
struct Play {
    clip: CueClip,
    gain: f32,
    asked: Instant,
}

/// One clip playing.
struct Voice {
    clip: CueClip,
    gain: f32,
    /// The next sample to play.
    at: usize,
    /// How many clips had been started when this one was, or was started over: the lowest has
    /// played longest.
    order: u64,
    /// When it was started or last played.
    heard: Instant,
}

/// A cut or restarted clip fading linearly to silence to avoid a step discontinuity.
struct Fading {
    clip: CueClip,
    gain: f32,
    /// The next sample to play.
    at: usize,
    /// Samples remaining in the fade-out.
    left: usize,
    /// Initial fade-out length used as the ramp denominator.
    total: usize,
}

/// What became of the clips the callback took.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CueCounts {
    /// Started, a start over included.
    pub started: u64,
    /// Of those started, the ones that took the place of another, which was cut.
    pub cut: u64,
    /// Not taken when asked for: too many waited already, for an output that was not running, or
    /// the clip was empty.
    pub refused: u64,
    /// Not started, or not gone on with, because it was too late for it.
    pub late: u64,
}

/// The end that asks for clips, and frees those that come back. For one thread at a time.
pub(crate) struct CueSender {
    plays: Producer<Play>,
    back: Consumer<CueClip>,
    out: usize,
    /// Clips not taken here, until the callback counts them with the rest.
    refused: Arc<AtomicU64>,
}

/// The audio thread's end.
pub(crate) struct CueMixer {
    plays: Consumer<Play>,
    back: Producer<CueClip>,
    voices: [Option<Voice>; MAX_CUES],
    fading: [Option<Fading>; MAX_CUES],
    started: u64,
    refused: Arc<AtomicU64>,
}

pub(crate) fn cues() -> (CueSender, CueMixer) {
    let (plays_in, plays) = RingBuffer::new(CUE_SLOTS);
    let (back_in, back) = RingBuffer::new(CUE_SLOTS);
    let refused = Arc::new(AtomicU64::new(0));
    (
        CueSender {
            plays: plays_in,
            back,
            out: 0,
            refused: refused.clone(),
        },
        CueMixer {
            plays,
            back: back_in,
            voices: array::from_fn(|_| None),
            fading: array::from_fn(|_| None),
            started: 0,
            refused,
        },
    )
}

impl CueSender {
    /// Asks for `clip` at `gain` (0 to 1) from the next pull on. False when it is empty or too many
    /// are out, which takes an output that is not running: it is not played then.
    pub fn play(&mut self, clip: CueClip, gain: f32, now: Instant) -> bool {
        self.collect();
        if clip.is_empty() || self.out == CUE_SLOTS {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let gain = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let play = Play {
            clip,
            gain,
            asked: now,
        };
        if self.plays.push(play).is_err() {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.out += 1;
        true
    }

    /// Lets go of the clips that came back; one nobody else holds is freed here.
    pub fn collect(&mut self) {
        while self.back.pop().is_ok() {
            self.out -= 1;
        }
    }
}

impl CueMixer {
    /// Hands a clip back, never freeing it here.
    fn give_back(&mut self, clip: CueClip) {
        if let Err(rtrb::PushError::Full(clip)) = self.back.push(clip) {
            // Never freed here: kept from being dropped at the cost of its memory.
            std::mem::forget(clip);
        }
    }

    /// Moves an interrupted clip into a fading slot, or returns it immediately if nothing was
    /// played yet or it already reached its end.
    fn fade_out(&mut self, clip: CueClip, gain: f32, at: usize) {
        if at == 0 || at >= clip.len() {
            self.give_back(clip);
            return;
        }
        let left = CUT_FADE_SAMPLES.min(clip.len() - at);
        let entry = Fading {
            clip,
            gain,
            at,
            left,
            total: left,
        };
        let place = |slot: &&mut Option<Fading>| slot.as_ref().map(|f| f.left);
        if let Some(slot) = self.fading.iter_mut().min_by_key(place)
            && let Some(replaced) = slot.replace(entry)
        {
            self.give_back(replaced.clip);
        }
    }

    /// Starts the clips asked for: one that plays already over again, one more than may play at once
    /// in place of the one that has played longest.
    fn take(&mut self, now: Instant, counts: &mut CueCounts) {
        while let Ok(Play { clip, gain, asked }) = self.plays.pop() {
            if now.saturating_duration_since(asked) > LATE {
                counts.late += 1;
                self.give_back(clip);
                continue;
            }
            counts.started += 1;
            self.started += 1;
            let order = self.started;
            let same = |voice: &&mut Voice| Arc::ptr_eq(&voice.clip, &clip);
            if let Some(voice) = self.voices.iter_mut().flatten().find(same) {
                if voice.at > 0 {
                    let old_clip = std::mem::replace(&mut voice.clip, clip);
                    let old_gain = std::mem::replace(&mut voice.gain, gain);
                    let old_at = std::mem::replace(&mut voice.at, 0);
                    voice.order = order;
                    voice.heard = now;
                    self.fade_out(old_clip, old_gain, old_at);
                } else {
                    voice.gain = gain;
                    voice.order = order;
                    voice.heard = now;
                    self.give_back(clip);
                }
                continue;
            }
            // A free place comes before every voice.
            let place = |voice: &&mut Option<Voice>| voice.as_ref().map(|voice| voice.order);
            let Some(place) = self.voices.iter_mut().min_by_key(place) else {
                continue;
            };
            let before = place.replace(Voice {
                clip,
                gain,
                at: 0,
                order,
                heard: now,
            });
            if let Some(before) = before {
                counts.cut += 1;
                self.fade_out(before.clip, before.gain, before.at);
            }
        }
    }

    /// Adds the clips playing to `out` (interleaved stereo), the callback running at `now`. With
    /// none playing `out` is left as it is.
    pub fn mix(&mut self, out: &mut [f32], now: Instant, counts: &mut CueCounts) {
        // Those the output left off in the middle of make room before any is started.
        for at in 0..MAX_CUES {
            if let Some(voice) =
                self.voices[at].take_if(|voice| now.saturating_duration_since(voice.heard) > LATE)
            {
                counts.late += 1;
                self.give_back(voice.clip);
            }
        }
        self.take(now, counts);
        counts.refused += self.refused.swap(0, Ordering::Relaxed);
        let mut playing = false;
        for at in 0..MAX_CUES {
            let Some(voice) = &mut self.voices[at] else {
                continue;
            };
            playing = true;
            let left = &voice.clip[voice.at..];
            let pairs = out.as_chunks_mut::<2>().0;
            let played = left.len().min(pairs.len());
            for (pair, sample) in pairs.iter_mut().zip(left) {
                let sample = sample * voice.gain;
                pair[0] += sample;
                pair[1] += sample;
            }
            voice.at += played;
            voice.heard = now;
            if voice.at == voice.clip.len()
                && let Some(voice) = self.voices[at].take()
            {
                self.give_back(voice.clip);
            }
        }
        for at in 0..MAX_CUES {
            let Some(fading) = &mut self.fading[at] else {
                continue;
            };
            let samples = &fading.clip[fading.at..];
            let pairs = out.as_chunks_mut::<2>().0;
            let played = fading.left.min(samples.len()).min(pairs.len());
            if played > 0 {
                playing = true;
            }
            let total = fading.total as f32;
            for (pair, sample) in pairs.iter_mut().zip(samples).take(played) {
                let sample = sample * (fading.gain * (fading.left as f32 / total));
                pair[0] += sample;
                pair[1] += sample;
                fading.at += 1;
                fading.left -= 1;
            }
            if (fading.left == 0 || fading.at == fading.clip.len())
                && let Some(fading) = self.fading[at].take()
            {
                self.give_back(fading.clip);
            }
        }
        if playing {
            // The limiter has done its work before: what the device would cut off is cut here, so
            // the echo canceller's reference is what is heard.
            for sample in out {
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
    }

    /// Hands back every clip, waiting or playing. Called off the audio thread while no callback
    /// holds this end.
    pub fn clear(&mut self) {
        for at in 0..MAX_CUES {
            if let Some(voice) = self.voices[at].take() {
                self.give_back(voice.clip);
            }
            if let Some(fading) = self.fading[at].take() {
                self.give_back(fading.clip);
            }
        }
        while let Ok(play) = self.plays.pop() {
            self.give_back(play.clip);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 480;

    fn clip(samples: usize, value: f32) -> CueClip {
        vec![value; samples].into()
    }

    /// One 10 ms pull of silence with the cues added, at `now`.
    fn pull(mixer: &mut CueMixer, now: Instant, counts: &mut CueCounts) -> Vec<f32> {
        let mut out = vec![0f32; 2 * BLOCK];
        mixer.mix(&mut out, now, counts);
        out
    }

    #[test]
    fn a_gain_is_held_to_0_to_1_and_an_empty_clip_is_not_taken() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let now = Instant::now();
        for (gain, heard) in [(-1.0, 0.0), (0.5, 0.25), (7.0, 0.5), (f32::NAN, 0.0)] {
            assert!(sender.play(clip(BLOCK, 0.5), gain, now));
            let out = pull(&mut mixer, now, &mut counts);
            assert!(out.iter().all(|s| *s == heard), "{gain}: {}", out[0]);
        }
        assert!(!sender.play(clip(0, 0.0), 1.0, now));
        pull(&mut mixer, now, &mut counts);
        assert_eq!((counts.started, counts.refused), (4, 1));
    }

    #[test]
    fn what_a_clip_adds_past_full_scale_is_cut_off_and_with_none_playing_nothing_is_changed() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let now = Instant::now();
        assert!(sender.play(clip(BLOCK, 0.9), 1.0, now));
        let mut out = vec![0.9f32; 2 * BLOCK];
        mixer.mix(&mut out, now, &mut counts);
        assert!(out.iter().all(|s| *s == 1.0));
        let mut out = vec![1.25f32; 2 * BLOCK];
        mixer.mix(&mut out, now, &mut counts);
        assert!(out.iter().all(|s| *s == 1.25));
    }

    #[test]
    fn a_clip_that_waited_or_was_left_off_for_more_than_2_s_is_not_played() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let asked = Instant::now();
        // After 2 s it still starts, later it does not.
        assert!(sender.play(clip(2 * BLOCK, 0.5), 1.0, asked));
        let started = asked + LATE;
        assert_eq!(pull(&mut mixer, started, &mut counts)[0], 0.5);
        assert!(sender.play(clip(BLOCK, 0.25), 1.0, asked));
        assert_eq!(
            pull(&mut mixer, started + 2 * LATE, &mut counts),
            vec![0.0; 2 * BLOCK],
            "neither the rest of the first nor the second"
        );
        let expected = CueCounts {
            started: 1,
            late: 2,
            ..CueCounts::default()
        };
        assert_eq!(counts, expected);
        sender.collect();
        assert_eq!(sender.out, 0);
    }

    #[test]
    fn however_many_clips_are_asked_for_with_nothing_pulling_each_comes_back() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let now = Instant::now();
        let clips: Vec<CueClip> = (0..CUE_SLOTS + 3).map(|_| clip(BLOCK, 0.1)).collect();
        let ask = |sender: &mut CueSender| {
            clips
                .iter()
                .filter(|clip| sender.play((*clip).clone(), 1.0, now))
                .count()
        };
        // Thrown away off the audio thread.
        assert_eq!(ask(&mut sender), CUE_SLOTS);
        mixer.clear();
        sender.collect();
        assert_eq!(sender.out, 0);
        assert!(clips.iter().all(|clip| Arc::strong_count(clip) == 1));
        assert!(pull(&mut mixer, now, &mut counts).iter().all(|s| *s == 0.0));
        assert_eq!(counts.refused, 3, "those that were not taken");
        // Taken by the callback, which plays the four asked for last.
        assert_eq!(ask(&mut sender), CUE_SLOTS);
        pull(&mut mixer, now, &mut counts);
        let expected = CueCounts {
            started: CUE_SLOTS as u64,
            cut: (CUE_SLOTS - MAX_CUES) as u64,
            refused: 6,
            late: 0,
        };
        assert_eq!(counts, expected);
        sender.collect();
        assert_eq!(sender.out, 0);
        assert!(clips.iter().all(|clip| Arc::strong_count(clip) == 1));
    }

    #[test]
    fn cutting_a_playing_cue_ramps_down_over_144_samples_and_returns_its_clip() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let now = Instant::now();
        let cut = clip(2 * BLOCK, 0.5);
        assert!(sender.play(cut.clone(), 1.0, now));
        for _ in 1..MAX_CUES {
            assert!(sender.play(clip(2 * BLOCK, 0.0), 1.0, now));
        }
        let first = pull(&mut mixer, now, &mut counts);
        assert!(first.iter().all(|&s| s == 0.5));

        // A fifth cue cuts the oldest playing voice after one block.
        assert!(sender.play(clip(BLOCK, 0.0), 1.0, now));
        let second = pull(&mut mixer, now, &mut counts);
        let pairs = second.as_chunks::<2>().0;
        assert!(pairs.iter().all(|pair| pair[0] == pair[1]));
        let left: Vec<f32> = pairs.iter().map(|pair| pair[0]).collect();

        let max_step = std::iter::once(0.5f32)
            .chain(left.iter().copied())
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_step <= 0.5 / 144.0 + 1e-5,
            "max step {max_step} exceeds linear 144-sample fade"
        );
        assert!(left[0] > 0.49 && left[143] > 0.0 && left[143] < 0.01);
        assert!(left[144..].iter().all(|&s| s == 0.0));
        assert_eq!(counts.cut, 1);

        sender.collect();
        assert_eq!(sender.out, 0);
        assert_eq!(Arc::strong_count(&cut), 1);
    }

    #[test]
    fn restarting_a_playing_cue_fades_out_the_old_playback_over_144_samples_while_starting_anew() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let now = Instant::now();
        // Leading silence separates the restarted start from the fading tail of the old playback.
        let mut samples = vec![0.0f32; 2 * BLOCK];
        samples[240..].fill(0.5);
        let cue: CueClip = samples.into();

        assert!(sender.play(cue.clone(), 1.0, now));
        let first = pull(&mut mixer, now, &mut counts);
        assert_eq!(first[2 * (BLOCK - 1)], 0.5);

        // Restart the active cue while it is one block in.
        assert!(sender.play(cue.clone(), 1.0, now));
        let second = pull(&mut mixer, now, &mut counts);
        let pairs = second.as_chunks::<2>().0;
        assert!(pairs.iter().all(|pair| pair[0] == pair[1]));
        let left: Vec<f32> = pairs.iter().map(|pair| pair[0]).collect();

        let max_step = std::iter::once(0.5f32)
            .chain(left[..240].iter().copied())
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_step <= 0.5 / 144.0 + 1e-5,
            "max step {max_step} exceeds linear 144-sample fade"
        );
        assert!(left[0] > 0.49 && left[143] > 0.0 && left[143] < 0.01);
        assert!(left[144..240].iter().all(|&s| s == 0.0));
        // The restarted playback reaches its non-zero region at sample 240 and finishes next block.
        assert!(left[240..].iter().all(|&s| s == 0.5));

        let third = pull(&mut mixer, now, &mut counts);
        assert!(third.iter().all(|&s| s == 0.5));
        assert_eq!(counts.started, 2);
        assert_eq!(counts.cut, 0);

        sender.collect();
        assert_eq!(sender.out, 0);
        assert_eq!(Arc::strong_count(&cue), 1);
    }

    #[test]
    fn clear_and_fading_slot_overflow_return_every_clip_and_fading_alone_clamps_output() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let now = Instant::now();

        // Clear mid-fade returns both the active voice and the fading clip.
        let cleared = clip(2 * BLOCK, 0.5);
        assert!(sender.play(cleared.clone(), 1.0, now));
        pull(&mut mixer, now, &mut counts);
        assert!(sender.play(cleared.clone(), 1.0, now));
        let mut short = vec![0.0f32; 2 * 32];
        mixer.mix(&mut short, now, &mut counts);
        mixer.clear();
        sender.collect();
        assert_eq!(sender.out, 0);
        assert_eq!(Arc::strong_count(&cleared), 1);

        // Fill all fading slots with staggered remaining lengths, then overflow with a fifth cut.
        let clips: Vec<CueClip> = (0..MAX_CUES + 1).map(|_| clip(2 * BLOCK, 0.25)).collect();
        for c in &clips[..MAX_CUES] {
            assert!(sender.play(c.clone(), 1.0, now));
        }
        pull(&mut mixer, now, &mut counts);
        for c in &clips[..MAX_CUES] {
            assert!(sender.play(c.clone(), 1.0, now));
            let mut step = vec![0.0f32; 2 * 20];
            mixer.mix(&mut step, now, &mut counts);
        }
        // `clips[0]` has the smallest remaining fade (64 samples) and is evicted first on overflow.
        assert!(sender.play(clips[MAX_CUES].clone(), 1.0, now));
        let mut one = vec![0.0f32; 2];
        mixer.mix(&mut one, now, &mut counts);
        sender.collect();
        assert_eq!(Arc::strong_count(&clips[0]), 2);
        assert_eq!(Arc::strong_count(&clips[1]), 3);
        for _ in 0..3 {
            pull(&mut mixer, now, &mut counts);
        }
        sender.collect();
        assert_eq!(sender.out, 0);
        assert!(clips.iter().all(|c| Arc::strong_count(c) == 1));

        // When no voice remains active, a fading clip alone still clamps `out` to full scale.
        let loud = clip(2 * BLOCK, 0.8);
        assert!(sender.play(loud.clone(), 1.0, now));
        for _ in 1..MAX_CUES {
            assert!(sender.play(clip(64, 0.0), 1.0, now));
        }
        let mut step = vec![0.0f32; 2 * 32];
        mixer.mix(&mut step, now, &mut counts);
        assert!(sender.play(clip(32, 0.0), 1.0, now));
        mixer.mix(&mut step, now, &mut counts);
        // All four voices finished; only `loud` remains in `fading`.
        let mut out = vec![0.9f32; 2 * 32];
        mixer.mix(&mut out, now, &mut counts);
        assert!(out.iter().all(|&s| s == 1.0));
        pull(&mut mixer, now, &mut counts);
        sender.collect();
        assert_eq!(sender.out, 0);
        assert_eq!(Arc::strong_count(&loud), 1);
    }

    #[test]
    fn cutting_a_cue_with_fewer_than_144_samples_left_ramps_smoothly_from_full_gain() {
        let (mut sender, mut mixer) = cues();
        let mut counts = CueCounts::default();
        let now = Instant::now();
        let tail = 40usize;
        let short = clip(BLOCK + tail, 0.5);
        assert!(sender.play(short.clone(), 1.0, now));
        for _ in 1..MAX_CUES {
            assert!(sender.play(clip(2 * BLOCK, 0.0), 1.0, now));
        }
        let first = pull(&mut mixer, now, &mut counts);
        assert!(first.iter().all(|&s| s == 0.5));

        // Cut `short` when only `tail` (< CUT_FADE_SAMPLES) samples remain.
        assert!(sender.play(clip(BLOCK, 0.0), 1.0, now));
        let second = pull(&mut mixer, now, &mut counts);
        let pairs = second.as_chunks::<2>().0;
        assert!(pairs.iter().all(|pair| pair[0] == pair[1]));
        let left: Vec<f32> = pairs.iter().map(|pair| pair[0]).collect();

        let max_step = std::iter::once(0.5f32)
            .chain(left.iter().copied())
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_step <= 0.5 / tail as f32 + 1e-5,
            "max step {max_step} exceeds linear {tail}-sample fade"
        );
        assert!((left[0] - 0.5).abs() < 1e-6);
        assert!((left[tail - 1] - 0.5 / tail as f32).abs() < 1e-6);
        assert!(left[tail..].iter().all(|&s| s == 0.0));

        sender.collect();
        assert_eq!(sender.out, 0);
        assert_eq!(Arc::strong_count(&short), 1);
    }
}
