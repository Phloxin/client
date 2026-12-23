// Echo cancellation: sonora's AEC3 (with the high-pass filter it enforces) at 48 kHz, and the
// far-end reference it needs, aligned to the microphone by the clocks.
//
// Every reference block comes with the time its first sample reaches the loudspeaker; every
// microphone block with the time its first sample was captured. The reference waits in a queue
// of its own and is handed to the canceller when its play time comes within `REFERENCE_LEAD` of
// the microphone block being processed, so the canceller is fed one reference block per
// microphone block in steady state, whatever the output's own latency (a Bluetooth output holds
// 150 ms and more), and always ahead of the echo it explains: the echo of a block played at P is
// captured at P plus the room's delay, never earlier. The delay reported to the canceller for each
// microphone block is the play time of the newest reference fed less that block's capture time,
// which is WebRTC's `(t_render − t_analyze) + (t_process − t_capture)` with the reference fed just
// before the capture is processed. AEC3 estimates the delay itself and takes the report as its
// starting point.
//
// When the two devices' clocks drift apart, the reference's play times and the microphone's
// capture times still sit on one clock (the caller's), so the reference stays aligned in time:
// the canceller simply gets one block more (or one fewer) per microphone block once in a while,
// each time the clocks have slipped a whole block (every 100 s at 100 ppm). Between those, the
// echo moves against the reference by up to one block, which AEC3's delay estimator and linear
// filter follow. The drift itself is estimated from the two streams' time stamps (`drift`), and
// the slips are counted (`ReferenceCounts::slips`).
// Nothing resamples the reference: AEC3 holds through 100 ppm either way, but with the output
// 300 ppm slower than the microphone it loses the echo for 10 to 15 s at a time (sonora fed one
// to one, without this queue, does the same).

use std::time::{Duration, Instant};

use sonora::config::{EchoCanceller as Aec3, MaxProcessingRate, Pipeline};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::{BLOCK, RATE};

/// How far ahead of the microphone block a reference block may be and still be fed with it. It
/// is the tolerance for clocks that say the echo comes earlier than it does: a reference stated
/// to play up to this much (less one block) after it really plays still reaches the canceller
/// before its echo.
pub const REFERENCE_LEAD: Duration = Duration::from_millis(50);
/// Reference blocks the queue holds: 640 ms.
pub const REFERENCE_SLOTS: usize = 64;
const BLOCK_DURATION: Duration = Duration::from_millis(10);
/// Blocks after the first reference fed before slips are counted: a second.
const SLIP_SETTLE_BLOCKS: u64 = 100;

#[derive(Clone, Copy)]
struct Slot {
    samples: [f32; BLOCK],
    play_time: Instant,
}

/// What happened to the reference since the chain was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReferenceCounts {
    /// Blocks handed in.
    pub pushed: u64,
    /// Blocks fed to the canceller.
    pub fed: u64,
    /// Blocks dropped because the queue was full (the oldest goes).
    pub dropped_full: u64,
    /// Blocks thrown away while the canceller was off.
    pub discarded: u64,
    /// Times the output or the microphone changed device (`restart`), and the blocks queued then,
    /// thrown away unfed: stamped for a device that no longer plays them.
    pub restarts: u64,
    pub dropped_restart: u64,
    /// Blocks dropped unfed because their whole block had already played when the microphone
    /// block they came with began: their echo had been processed before they came, and fed then
    /// they would stand for audio that is not in the microphone block.
    pub late: u64,
    /// Microphone blocks processed by the canceller with no reference fed for them.
    pub starved: u64,
    /// Reference blocks fed or dropped late less microphone blocks processed, counted from a
    /// second after the first reference was fed: positive when the output has delivered more
    /// than the microphone, one for each whole block the clocks slipped (an extra reference block
    /// fed), negative for each missing one. Jitter in when blocks arrive evens out in it.
    pub slips: i64,
}

pub struct EchoCanceller {
    apm: Box<AudioProcessing>,
    slots: Box<[Slot]>,
    head: usize,
    len: usize,
    render_out: Box<[f32; BLOCK]>,
    /// The play time of the newest reference block fed.
    newest_fed: Option<Instant>,
    reported_delay_ms: i32,
    pub counts: ReferenceCounts,
    /// Blocks processed since the first reference was fed, and the fed and processed counts the
    /// slips count from.
    since_first: u64,
    slip_base: Option<(u64, u64)>,
    processed: u64,
}

/// One block's facts from the canceller.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EchoFacts {
    /// The delay reported to the canceller for this block, ms.
    pub reported_delay_ms: i32,
    /// AEC3's own estimate of the delay, ms.
    pub estimated_delay_ms: Option<i32>,
    /// Echo return loss as AEC3 reports it (far end over its echo at the microphone), dB.
    pub erl_db: Option<f32>,
    /// Echo return loss enhancement as AEC3 reports it (echo at the microphone over what is left),
    /// dB.
    pub erle_db: Option<f32>,
    /// Reference blocks fed with this microphone block.
    pub fed: u8,
}

fn ms_between(later: Instant, earlier: Instant) -> f64 {
    if later >= earlier {
        (later - earlier).as_secs_f64() * 1000.0
    } else {
        -((earlier - later).as_secs_f64() * 1000.0)
    }
}

impl EchoCanceller {
    pub fn new() -> Self {
        let config = Config {
            echo_canceller: Some(Aec3::default()),
            // sonora's default is 32 kHz inside, which cuts everything above 16 kHz.
            pipeline: Pipeline {
                maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                ..Default::default()
            },
            ..Default::default()
        };
        let apm = Box::new(
            AudioProcessing::builder()
                .config(config)
                .capture_config(StreamConfig::new(RATE, 1))
                .render_config(StreamConfig::new(RATE, 1))
                .build(),
        );
        let empty = Slot {
            samples: [0.0; BLOCK],
            play_time: Instant::now(),
        };
        EchoCanceller {
            apm,
            slots: vec![empty; REFERENCE_SLOTS].into_boxed_slice(),
            head: 0,
            len: 0,
            render_out: Box::new([0.0; BLOCK]),
            newest_fed: None,
            reported_delay_ms: 0,
            counts: ReferenceCounts::default(),
            since_first: 0,
            slip_base: None,
            processed: 0,
        }
    }

    /// Queues one reference block, each NaN or infinity in it replaced with silence (one would stay
    /// in the canceller's model for good). The oldest goes when the queue is full. Returns how
    /// many samples were replaced.
    pub fn push(&mut self, samples: &[f32; BLOCK], play_time: Instant) -> u64 {
        self.counts.pushed += 1;
        if self.len == REFERENCE_SLOTS {
            self.head = (self.head + 1) % REFERENCE_SLOTS;
            self.len -= 1;
            self.counts.dropped_full += 1;
        }
        let at = (self.head + self.len) % REFERENCE_SLOTS;
        self.slots[at].samples.copy_from_slice(samples);
        self.slots[at].play_time = play_time;
        self.len += 1;
        crate::clean(&mut self.slots[at].samples)
    }

    /// Throws the queued reference away (the canceller is off).
    pub fn discard(&mut self) {
        self.counts.discarded += self.len as u64;
        self.head = 0;
        self.len = 0;
        self.newest_fed = None;
        self.since_first = 0;
        self.slip_base = None;
    }

    /// The output or the microphone changed device: what is queued was stamped for the devices
    /// before, and fed it would stand for audio that never played (an output with a long latency
    /// leaves blocks stamped far ahead, which would hold up the new device's blocks behind them
    /// until those are late). Thrown away and counted; the next block fed starts the alignment
    /// afresh. The canceller's model stays.
    pub fn restart(&mut self) {
        self.counts.restarts += 1;
        self.counts.dropped_restart += self.len as u64;
        self.head = 0;
        self.len = 0;
        self.newest_fed = None;
        self.since_first = 0;
        self.slip_base = None;
    }

    /// Feeds the reference due for the microphone block captured at `capture_time`, then cancels
    /// the echo in it: `input` in, `output` out. False with the facts when the canceller refused
    /// the block: `output` then holds nothing of it.
    pub fn process(
        &mut self,
        input: &[f32; BLOCK],
        output: &mut [f32; BLOCK],
        capture_time: Instant,
    ) -> (EchoFacts, bool) {
        let due = capture_time + REFERENCE_LEAD;
        let mut fed = 0u8;
        while self.len > 0 {
            let slot = &self.slots[self.head];
            if slot.play_time >= due {
                break;
            }
            if slot.play_time + BLOCK_DURATION <= capture_time {
                // Wholly played before this microphone block began (a backlog after the output
                // or its ring stalled).
                self.counts.late += 1;
            } else {
                let play_time = slot.play_time;
                let _ = self
                    .apm
                    .process_render_f32(&[&slot.samples[..]], &mut [&mut self.render_out[..]]);
                self.newest_fed = Some(play_time);
                self.counts.fed += 1;
                fed = fed.saturating_add(1);
            }
            self.head = (self.head + 1) % REFERENCE_SLOTS;
            self.len -= 1;
        }
        self.processed += 1;
        if self.newest_fed.is_some() {
            self.since_first += 1;
            let delivered = self.counts.fed + self.counts.late;
            // A second in, whatever had piled up before the first block is behind us.
            if self.since_first == SLIP_SETTLE_BLOCKS {
                self.slip_base = Some((delivered, self.processed));
            }
            if let Some((delivered_base, processed_base)) = self.slip_base {
                self.counts.slips =
                    (delivered - delivered_base) as i64 - (self.processed - processed_base) as i64;
            }
        }
        if fed == 0 {
            self.counts.starved += 1;
            if self.newest_fed.is_none() {
                // Nothing has played yet: the far end is silence until its first block is due.
                // Fed as such, the canceller starts as it would with a short output latency; left
                // without a reference for the time a long one holds back (250 ms: 25 blocks), it
                // took 2 s instead of 0.25 s to reach 20 dB.
                let silence = [0.0f32; BLOCK];
                let _ = self
                    .apm
                    .process_render_f32(&[&silence[..]], &mut [&mut self.render_out[..]]);
            }
        }
        if let Some(newest) = self.newest_fed {
            self.reported_delay_ms =
                ms_between(newest, capture_time).round().clamp(0.0, 500.0) as i32;
        }
        let _ = self.apm.set_stream_delay_ms(self.reported_delay_ms);
        let cancelled = self
            .apm
            .process_capture_f32(&[&input[..]], &mut [&mut output[..]])
            .is_ok();
        let stats = self.apm.statistics();
        let facts = EchoFacts {
            reported_delay_ms: self.reported_delay_ms,
            estimated_delay_ms: stats.delay_ms,
            erl_db: stats.echo_return_loss.map(|v| v as f32),
            erle_db: stats.echo_return_loss_enhancement.map(|v| v as f32),
            fed,
        };
        (facts, cancelled)
    }

    /// Reference blocks waiting.
    pub fn queued(&self) -> usize {
        self.len
    }

    /// From now on the canceller refuses every block with an error (its APM is set up for a rate it
    /// does not take).
    #[cfg(test)]
    pub(crate) fn refuse_capture(&mut self) {
        *self.apm = AudioProcessing::builder()
            .capture_config(StreamConfig::new(7_900, 1))
            .render_config(StreamConfig::new(7_900, 1))
            .build();
    }
}
