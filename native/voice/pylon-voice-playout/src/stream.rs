// One remote speaker's jitter buffer: Opus packets in, in any order and at any time, and 48 kHz
// stereo samples out at the device's pace.
//
// The sender's timeline (RTP timestamps) maps onto the device's by a delay: a frame's delay is
// when it is pulled to play (its play time less the output's latency: the arrival clock's time of
// it) less its RTP time less the base, the least transit (arrival less RTP time) of the last 10 s.
// Whether a packet is there when its frame is pulled depends on the pull's wall time, so the
// output's latency is no part of the delay; the ear hears a frame that much later still. A packet
// as fast as the fastest one is pulled `delay` after it came. The target delay covers the
// lateness (transit above the base) of most packets of the window, and
// the stream moves its delay toward it where nobody hears it: in silence and at the start of a
// talk spurt first, since that costs nothing; in speech by taking a pitch period out of the
// decoded audio (accelerate) or playing one twice (preemptive expand, before the buffer runs dry
// rather than after); and only when the audio has no clean period, by dropping its quietest
// buffered frame. A delay more than a second too long (a stalled receiver, an outage that then
// delivered everything at once) is not played out: the stream jumps to the target, and its
// window starts afresh. A path whose latency stepped up and stays up leaves the window's base
// behind it: every packet then comes just in time, the delay reads far over the target while
// nothing is buffered, and accelerating that empty buffer only runs it dry again. Underruns in
// a row while the delay reads that high mean the base is stale: the window starts afresh from
// the packet that just came. A stall of the receiver itself (a pull far later than the one before)
// says nothing about the network: what came across it stays out of the window.
//
// A hold (`set_hold`) is a floor under the target that the jitter does not ask for: a stream's
// sound waiting for its picture. The delay must reach it even with packets buffered: while a hold
// keeps the target over the delay, the stream adds silence where the sound is silent, and in sound
// plays a period twice whenever it may, at `hold_expand_rate`; sound with few clean periods (much
// music) has its best period repeated anyway once none was found for `hold_unclean_after_ms`. A
// hold let go leaves the delay over the target, which comes down as any excess does.
//
// Each pull notes the sender's timestamp of the first sample it hands out (`played`), from the
// frames the output buffer was made of: what a picture is synced to.
//
// Nothing in `pull` allocates, locks, logs or calls the system: the packets wait in fixed slots,
// the samples are made in a fixed buffer, and libopus decodes on the stack.

use std::time::{Duration, Instant};

use crate::{
    CHANNELS, SAMPLE_RATE,
    buffer::{MAX_PAYLOAD, PacketBuffer, Refused, SlotState},
    jitter::JitterEstimator,
    opus::{
        MAX_PACKET_SAMPLES, MIN_FRAME_SAMPLES, OpusDecoder, OpusError, is_dtx_packet,
        packet_has_fec, packet_samples,
    },
    stretch::{self, Analysis, HISTORY, MAX_BLOCK, MAX_LAG, MIN_LAG, Shape, ramp},
};

/// Samples per channel in 10 ms: the unit of comfort noise and of concealment inserted while
/// waiting. libopus's SILK concealment makes no less than 10 ms at a time.
const STEP: usize = SAMPLE_RATE as usize / 100;
/// A frame's samples per channel when no packet said otherwise: 20 ms.
const DEFAULT_FRAME: usize = SAMPLE_RATE as usize / 50;
/// The fade into audio after concealment faded to silence: 10 ms.
const FADE_IN: usize = STEP;
/// The crossfade where a frame was taken out: 5 ms.
const SPLICE: usize = STEP / 2;
/// Samples per channel crossfaded from the extrapolated concealment tail into the next real
/// frame: 5 ms (covers libopus's 2.5 ms MDCT overlap plus a 2.5 ms blend).
const PLC_MERGE: usize = STEP / 2;
/// Entry crossfade from libopus's initial concealment samples into synthesized PCM: 1.25 ms.
const PLC_ENTRY_FADE: usize = MIN_FRAME_SAMPLES / 2;
/// Fallback OLA period when history is unpitched or weakly correlated: 10 ms.
const PLC_FALLBACK_LAG: usize = STEP;
/// Minimum normalised cross-correlation to adopt a detected pitch lag for concealment synthesis.
const PLC_MIN_CORRELATION: f32 = 0.60;
/// Maximum overlap-add crossfade inside the periodic concealment template: 5 ms.
const PLC_MAX_OVERLAP: usize = STEP / 2;
/// Mean-square ratio below which libopus's concealed tail counts as an energy collapse: -18 dB.
const PLC_COLLAPSE_RATIO: f32 = 0.015_848_932;
/// Per-sample amplitude decay matching -2.0 dB per 20 ms (`10^(-2/20)^(1/960)`).
const PLC_STEP_DECAY: f32 = 0.999_760_15;
/// Mean-square decay per 20 ms for tracking cumulative collapse across consecutive lost frames:
/// -3.0 dB per 20 ms.
const PLC_EXPECTED_ENERGY_DECAY: f32 = 0.501_187_2;
/// The frames decoded ahead to find the quietest to drop: 120 ms at the most.
const LOOKAHEAD_FRAMES: usize = 6;
const LOOKAHEAD_SAMPLES: usize = MAX_PACKET_SAMPLES;
/// Room for the most one production makes: a lookahead, or the longest packet and a frame of
/// inserted silence after it.
const OUTPUT_CAPACITY: usize = LOOKAHEAD_SAMPLES + 2 * MAX_PACKET_SAMPLES;
/// Frame events kept until read.
const EVENTS: usize = 128;
/// How far under the target the delay may be before silence is added: a talk spurt starts within
/// a sample of the target, and the window's base moves by a few hundred microseconds when its
/// fastest packet leaves it.
const SILENCE_TOLERANCE_US: i64 = 2_500;
/// The estimate replaces the initial target once the window holds this much.
const WARMUP_US: i64 = 1_000_000;
/// The most periods one accelerate takes out of a block.
const MAX_CUTS: usize = 8;
/// The most places in a block where accelerate looks for a clean period, and how far apart:
/// 30 ms of a block, unvoiced stretches stepped over.
const MAX_SEARCHES: usize = 6;
const SEARCH_STEP: usize = 2 * MIN_LAG;
/// The crossfade where the stream jumps to catch up: 10 ms.
const CATCH_UP_FADE: usize = STEP;
/// A pull this long after the one before is a stall of the receiver (a device pulls every few
/// to a hundred milliseconds), and what came in the burst this long after it was read late too.
const PULL_GAP_US: i64 = 200_000;
const GAP_BURST_US: i64 = 20_000;
/// How far under the target the delay must be (beside the margin to the pull) for expand.
const EXPAND_UNDER_US: i64 = 500;
/// This many underruns within `REBASE_WITHIN_US`, each while the delay read more than the
/// accelerate threshold over the target, start the window afresh with the newest packet's base.
const REBASE_UNDERRUNS: usize = 3;
const REBASE_WITHIN_US: i64 = 1_000_000;
/// The longest hold: a picture more than a second behind its sound is a fault of the picture's
/// path, not something to wait for. A second is well inside the packet buffer (2.5 s of 10 ms
/// packets).
const MAX_HOLD_US: i64 = 1_000_000;
/// Stretches of the output buffer kept for the timestamp a pull starts with: one production makes
/// six frames at most.
const SEGMENTS: usize = 8;

/// The delay rules' numbers. The defaults are the ones the stream is meant to run with; the
/// others exist to measure the rules against each other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayoutConfig {
    /// The target until the window holds 1 s of packets (it may rise above it before then).
    pub initial_target_ms: u32,
    pub min_target_ms: u32,
    pub max_target_ms: u32,
    /// The transit window the jitter is measured over.
    pub jitter_window_ms: u32,
    /// The share of the window's packets the target delay is late enough for.
    pub jitter_percentile: f64,
    /// Whether a packet the stream ran dry for during speech lifts the target to its lateness
    /// for `underrun_hold_ms` (while it is in the window), beyond the percentile; for
    /// `lone_underrun_hold_ms` when it is the only one in a while.
    pub raise_target_on_underrun: bool,
    pub underrun_hold_ms: u32,
    /// How long the raise is kept instead when no other packet the stream ran dry for came in
    /// the `lone_underrun_within_ms` before it.
    pub lone_underrun_hold_ms: u32,
    pub lone_underrun_within_ms: u32,
    /// Whether the packets that come in the burst that ends a dry spell (those sent while the
    /// stream waited) count with the packet it waited for: they raise the target as long as it
    /// does, and neither counts in the percentile. Otherwise they count in it, and once they are
    /// more of the window than the percentile leaves out they keep their lateness in the target
    /// for the whole window.
    pub burst_with_underrun: bool,
    /// The least target while a frame was lost within the jitter window: the packet after a lost
    /// one is then usually here in time for its FEC. At or below `min_target_ms` it does nothing.
    pub min_target_with_loss_ms: u32,
    /// How far above the target the delay must be, and for how long in continuous speech, before
    /// a frame of speech is dropped, and the least time between two such drops.
    pub drop_above_target_ms: u32,
    pub drop_after_ms: u32,
    pub drop_interval_ms: u32,
    /// Time-scale modification of speech: accelerate and preemptive expand.
    pub time_stretch: bool,
    /// Accelerate once the delay has been more than this above the target for this long, and
    /// go on until it is within a period of the target.
    pub accelerate_above_target_ms: u32,
    pub accelerate_after_ms: u32,
    /// The share of the output that accelerate may take out (0.15: 15 % faster), rising
    /// linearly to `accelerate_max_rate` (1.0: twice as fast) as the delay's excess grows to
    /// `accelerate_max_rate_above_ms`.
    pub accelerate_rate: f32,
    pub accelerate_max_rate: f32,
    pub accelerate_max_rate_above_ms: u32,
    /// Expand when the delay is more than this under the target and nothing after the frame
    /// being played is buffered, adding at most this share of the output.
    pub expand_below_target_ms: u32,
    pub expand_rate: f32,
    /// A period is taken out or repeated only when its two copies correlate at least this well,
    /// or they are quieter than `stretch_low_energy_dbfs` (RMS).
    pub stretch_min_correlation: f32,
    pub stretch_low_energy_dbfs: f32,
    /// Whether accelerate and expand measure the delay as of the start of the pull a frame
    /// starts in (what a packet must have come by to be inserted in time) rather than as of the
    /// frame's first sample; expand then also needs the delay itself 0.5 ms under the target.
    pub stretch_from_pull_start: bool,
    /// A delay more than this above the target is skipped at once to the target.
    pub catch_up_above_target_ms: u32,
    /// A decoded frame quieter than this (RMS, dB below full scale) counts as silence.
    pub silence_threshold_dbfs: f32,
    /// Continuous concealment fades to silence after this.
    pub conceal_fade_after_ms: u32,
    /// A jump of the sequence number or of the timestamp (against the arrival times) larger
    /// than this is a sender that started over.
    pub restart_jump_ms: u32,
    /// Whether three underruns within a second, each while the delay read more than
    /// `accelerate_above_target_ms` over the target, start the jitter window afresh from the
    /// newest packet: the path's latency stepped up and the window's base is stale.
    pub rebase_on_underruns: bool,
    /// While a hold keeps the delay under the target in sound: the share of the output that
    /// expand may add to reach it (with packets buffered or not), and how long no clean period
    /// may be found before the best one there is is repeated anyway.
    pub hold_expand_rate: f32,
    pub hold_unclean_after_ms: u32,
}

impl PlayoutConfig {
    /// A stream's sound (a share's), not a voice. Everything as a voice's but the floor, 40 ms
    /// where a voice has 20: the app's own path gives a share's sound a jitter buffer target of
    /// 40 ms (a floor under the estimate, as this is), and the sound of a share is mostly music,
    /// whose concealment is heard far more than speech's, with no conversation that a shorter
    /// delay would help. Its picture takes longer than its sound anyway, so the floor costs
    /// nothing in sync. With the floor at 40 ms the floor after a loss (40 ms) adds nothing.
    ///
    /// After its sender stalls, a share's sound (and its picture, held to it) would otherwise stay
    /// as late as the stall for ten seconds, and longer still on music with no clean period: so a
    /// lone stall's raise is kept 2 s, and 10 s as a voice's only when another came in the 20 s
    /// before it (a path that stalls again and again would otherwise run dry at every stall). The
    /// packets sent during the stall count with it, or a stall longer than about a third of a
    /// second keeps its excess in the percentile for the whole window anyway. The way back down
    /// is gentle, the picture following it: at most 15 % faster where the sound has clean
    /// periods, and where it has none one frame dropped, in the quietest place of the next
    /// 120 ms, every 250 ms at most once the delay has been 20 ms over the target for half a
    /// second.
    pub fn stream_audio() -> Self {
        PlayoutConfig {
            min_target_ms: 40,
            lone_underrun_hold_ms: 2_000,
            lone_underrun_within_ms: 20_000,
            burst_with_underrun: true,
            accelerate_max_rate: 0.15,
            drop_interval_ms: 250,
            drop_after_ms: 500,
            drop_above_target_ms: 20,
            ..PlayoutConfig::default()
        }
    }
}

impl Default for PlayoutConfig {
    fn default() -> Self {
        PlayoutConfig {
            initial_target_ms: 40,
            min_target_ms: 20,
            max_target_ms: 400,
            jitter_window_ms: 10_000,
            jitter_percentile: 0.97,
            raise_target_on_underrun: true,
            underrun_hold_ms: 10_000,
            lone_underrun_hold_ms: 10_000,
            lone_underrun_within_ms: 20_000,
            burst_with_underrun: false,
            min_target_with_loss_ms: 40,
            drop_above_target_ms: 60,
            drop_after_ms: 2_000,
            drop_interval_ms: 1_000,
            time_stretch: true,
            accelerate_above_target_ms: 10,
            accelerate_after_ms: 200,
            accelerate_rate: 0.15,
            accelerate_max_rate: 1.0,
            accelerate_max_rate_above_ms: 500,
            expand_below_target_ms: 2,
            expand_rate: 0.15,
            stretch_min_correlation: 0.9,
            stretch_low_energy_dbfs: -45.0,
            stretch_from_pull_start: true,
            catch_up_above_target_ms: 1_000,
            silence_threshold_dbfs: -55.0,
            conceal_fade_after_ms: 100,
            restart_jump_ms: 3_000,
            rebase_on_underruns: true,
            hold_expand_rate: 0.25,
            hold_unclean_after_ms: 200,
        }
    }
}

/// The first sample a pull handed out: its RTP timestamp as on the wire and when it plays (the
/// pull's play time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayedSample {
    pub timestamp: u32,
    pub plays_at: Instant,
}

/// One Opus RTP packet of the stream.
#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    /// The sequence number unwrapped across its 16 bit wraps (`PlayoutStream::unwrap_seq` makes
    /// one from the wire's).
    pub seq: u64,
    /// The RTP timestamp, 48 kHz.
    pub timestamp: u32,
    pub marker: bool,
    pub payload: &'a [u8],
}

/// What became of an inserted packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insert {
    Buffered,
    /// Already buffered or played.
    Duplicate,
    /// Its play time passed without it.
    Late,
    /// Not an Opus packet, or too long.
    Invalid,
    /// Further ahead than the buffer reaches.
    TooFarAhead,
    /// A jump that looks like the sender starting over, held until the next packet confirms it.
    Held,
    /// The next packet confirmed the jump: the stream started over with both.
    Restarted,
}

/// What a stretch of the output is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// A packet as it came.
    Decoded,
    /// A lost frame rebuilt from the in-band FEC of the packet after it.
    Recovered,
    /// A lost frame concealed (or, after the fade, silence in its place).
    Concealed,
    /// Concealment inserted while the next packet is late: the delay grows by it.
    Inserted,
    /// The sender's silence: comfort noise, or silence added to move the delay.
    Comfort,
    /// Nothing to play.
    Silence,
    /// A decoded frame taken out to shorten the delay. Not in the output.
    Dropped,
    /// Decoded frames with pitch periods taken out: shorter than they came.
    Accelerated,
    /// A decoded frame with a pitch period played twice: longer than it came.
    Expanded,
    /// Audio jumped over to bring a delay far too long back to the target. Not in the output;
    /// its `samples` are how much was jumped.
    Skipped,
}

/// One stretch of the output, for diagnostics and measurement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameEvent {
    /// Where it starts in the stream's output, counted in samples per channel from its start.
    /// A dropped frame's is where it would have been.
    pub position: u64,
    pub samples: u32,
    pub kind: FrameKind,
    /// The unwrapped RTP timestamp of its first sample, for frames on the sender's timeline.
    pub timestamp: Option<i64>,
    /// Its delay, for frames on the sender's timeline: the jitter buffer's alone, without the
    /// output's latency.
    pub delay_ms: Option<f32>,
    /// Samples at its start crossfaded with the frame dropped before it.
    pub spliced: u32,
}

/// A stream's counters since it was made, and its delay now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayoutStats {
    /// Packets that came, duplicates and invalid ones left out (late ones in).
    pub packets_received: u64,
    /// Frames whose packet had not come by their play time.
    pub lost: u64,
    /// Of those, rebuilt from in-band FEC.
    pub fec_recovered: u64,
    /// Lost frames concealed, and concealment inserted while waiting for a late packet.
    pub concealed_ms: f64,
    pub late_dropped: u64,
    pub duplicates: u64,
    /// Invalid packets, packets beyond the buffer, and lone jumps that were not a restart.
    pub discarded: u64,
    /// The delay as of the last frame played: the jitter buffer's alone, without the output's
    /// latency (what reaches the ear is this plus the play time's lead over the pull).
    pub current_delay_ms: f32,
    pub target_delay_ms: f32,
    /// The percentile's lateness above the window's fastest packet.
    pub jitter_ms: f32,
    /// Frames of speech dropped to shorten the delay.
    pub frames_dropped: u64,
    pub dropped_ms: f64,
    /// Concealment inserted while the next packet was late (in 10 ms steps).
    pub frames_inserted: u64,
    pub inserted_ms: f64,
    /// Silence taken out of or added to the sender's silence to move the delay.
    pub silence_removed_ms: f64,
    pub silence_added_ms: f64,
    /// The sender's silence played (comfort noise or silence).
    pub comfort_ms: f64,
    /// Times the stream ran dry in speech and the packet then came.
    pub underruns: u64,
    /// Pitch periods taken out of speech (accelerate) and played twice (expand), and their time.
    pub periods_removed: u64,
    pub accelerated_ms: f64,
    pub periods_repeated: u64,
    pub expanded_ms: f64,
    /// Times accelerate or expand was due but found no clean period.
    pub stretch_refused: u64,
    /// Jumps to the target from a delay far too long, and the audio jumped over.
    pub catch_ups: u64,
    pub caught_up_ms: f64,
    /// Pulls that came more than 200 ms after the one before (the receiver stalled), and the
    /// packets that came across such a gap, whose lateness was left out of the jitter window.
    pub pull_gaps: u64,
    pub gap_packets: u64,
    pub restarts: u64,
    /// Times the window started afresh because underruns came while the delay read far over
    /// the target (`PlayoutConfig::rebase_on_underruns`).
    pub rebases: u64,
    /// How much of `target_delay_ms` is there only for the hold (`set_hold`).
    pub hold_ms: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Nothing played yet since the start or a restart.
    Idle,
    /// Playing the sender's frames.
    Playing,
    /// The next frame is late and nothing after it is here: concealment is inserted.
    Waiting,
    /// The sender is silent: comfort noise until the next talk spurt is due.
    Silent,
}

/// The highest packet so far, for unwrapping timestamps and spotting jumps.
#[derive(Clone, Copy, Debug)]
struct Highest {
    seq: u64,
    ts: i64,
    arrival_us: i64,
}

#[derive(Clone, Copy, Debug)]
struct Held {
    seq: u64,
    timestamp: u32,
    marker: bool,
    len: usize,
    arrival_us: i64,
}

/// What a period search came to.
enum Found {
    Clean(stretch::Period),
    /// No period correlates well enough, and the audio is not quiet.
    Unclean,
    /// The clean periods are all longer than the delay may move.
    TooLong,
}

/// A frame decoded during one production, before it is committed to the output.
#[derive(Clone, Copy, Debug, Default)]
struct Decoded {
    offset: usize,
    samples: usize,
    ts: i64,
    delay_us: i64,
    energy: f32,
}

/// A stretch of the output buffer as it was made, for the sender's timestamp at a place in it.
#[derive(Clone, Copy, Debug, Default)]
struct Segment {
    offset: usize,
    len: usize,
    /// The sender's samples it plays: more than `len` with periods taken out, fewer with one
    /// played twice.
    input: usize,
    /// The unwrapped RTP timestamp of its first sample; `None` for what is not on the sender's
    /// timeline (silence, comfort noise, concealment while waiting or past its fade).
    ts: Option<i64>,
}

#[derive(Default)]
struct Counters {
    received: u64,
    lost: u64,
    fec_recovered: u64,
    concealed: u64,
    late: u64,
    duplicates: u64,
    discarded: u64,
    frames_dropped: u64,
    dropped: u64,
    frames_inserted: u64,
    inserted: u64,
    silence_removed: u64,
    silence_added: u64,
    comfort: u64,
    underruns: u64,
    restarts: u64,
    periods_removed: u64,
    accelerated: u64,
    periods_repeated: u64,
    expanded: u64,
    stretch_refused: u64,
    catch_ups: u64,
    caught_up: u64,
    pull_gaps: u64,
    gap_packets: u64,
    rebases: u64,
}

/// A jitter buffer and decoder for one remote stream.
pub struct PlayoutStream {
    config: PlayoutConfig,
    decoder: OpusDecoder,
    buffer: PacketBuffer,
    jitter: JitterEstimator,
    epoch: Option<Instant>,

    /// Any packet accepted since the start or a restart.
    started: bool,
    /// The play position on the sender's timeline is set (the first frame was due).
    timeline: bool,
    next_seq: u64,
    play_ts: i64,
    last_samples: usize,
    last_was_dtx: bool,
    highest: Option<Highest>,
    held: Option<Held>,
    held_payload: Box<[u8]>,

    mode: Mode,
    /// Comfort noise from the decoder in silence, rather than zeros.
    comfort: bool,
    conceal_run: usize,
    faded: bool,
    fade_out_pending: bool,
    waiting_samples: u64,
    waiting_frames: u64,
    /// Where the waiting began in the output.
    waiting_position: u64,
    /// Where the current silence began on the sender's timeline, and what was played of it.
    silence_from: Option<i64>,
    silence_played: u64,

    target_us: i64,
    /// The target without the hold, and the hold.
    natural_target_us: i64,
    hold_us: i64,
    /// Since when (on the arrival clock) a hold has found no clean period to repeat.
    hold_refused_since_us: Option<i64>,
    delay_us: i64,
    over_since_us: Option<i64>,
    last_drop_us: i64,
    silence_threshold: f32,
    /// When a frame was last lost, on the arrival clock, for the floor under the target.
    last_loss_us: Option<i64>,

    /// Since when the delay has been far enough above the target to accelerate, and whether
    /// an accelerate is under way.
    accelerate_since_us: Option<i64>,
    accelerating: bool,
    /// The output positions before which no further accelerate or expand starts.
    accelerate_from: u64,
    expand_from: u64,
    stretch_threshold: f32,
    analysis: Analysis,
    /// When the stream was last pulled, and when the last gap in the pulls ended: on the clock
    /// the packets' arrival times are read from, as they are compared with those.
    last_pull_us: Option<i64>,
    gap_ended_us: Option<i64>,
    /// When the current pull's first sample plays.
    pull_now_us: i64,
    /// How far the current pull's play time is ahead of the pull on the arrival clock: the
    /// output's latency. A play time less this is the same moment on the arrival clock.
    pull_lead_us: i64,
    /// Duration of the current output pull: a frame starting near the end of a pull is checked
    /// up to this long before its play time, so the target delay reserves room for it above the
    /// jitter estimate.
    pull_us: i64,
    /// Until when (on the arrival clock) a gap in the pulls has just ended: the lost frames found
    /// at the play position until then whose play time passed meanwhile are skipped at once, not
    /// concealed one by one. What was buffered before the gap still plays first.
    after_gap_until: Option<i64>,
    /// When (on the arrival clock) the latest underruns came that found the delay reading far
    /// over the target, oldest first: the last `REBASE_UNDERRUNS` - 1.
    stale_underruns: [Option<i64>; REBASE_UNDERRUNS - 1],
    /// The window started afresh after a latency step: its first second is not held up to the
    /// initial target, which is for a path nothing is known of yet.
    rebased: bool,
    /// The last samples handed out, for expand to repeat a period from and for concealment
    /// collapse detection and synthesis.
    history: Box<[f32]>,
    history_len: usize,
    /// Per-channel periodic PCM template (each channel owns `MAX_LAG` samples) synthesized when
    /// libopus concealment collapses in energy, plus its playback phase, decay gain, and whether
    /// the next real decoded frame must crossfade out of it (`Merge`).
    plc_template: Box<[f32]>,
    plc_active: [bool; CHANNELS],
    plc_lag: [usize; CHANNELS],
    plc_phase: [usize; CHANNELS],
    plc_gain: [f32; CHANNELS],
    plc_tmpl_energy: [f32; CHANNELS],
    merge_pending: [bool; CHANNELS],
    merge_extended: [bool; CHANNELS],
    pre_conceal_energy: [f32; CHANNELS],

    output: Box<[f32]>,
    output_pos: usize,
    output_len: usize,
    produced: u64,
    /// What the output buffer was made of, and the first sample the last pull handed out.
    segments: [Segment; SEGMENTS],
    segment_count: usize,
    played: Option<PlayedSample>,

    events: Box<[FrameEvent]>,
    events_head: usize,
    events_len: usize,

    counters: Counters,
}

fn ts_us(ts: i64) -> i64 {
    (ts * 1_000_000).div_euclid(SAMPLE_RATE as i64)
}

fn samples_us(samples: usize) -> i64 {
    samples as i64 * 1_000_000 / SAMPLE_RATE as i64
}

fn us_samples(us: i64) -> i64 {
    us * SAMPLE_RATE as i64 / 1_000_000
}

fn samples_ms(samples: u64) -> f64 {
    samples as f64 * 1000.0 / SAMPLE_RATE as f64
}

fn ms_us(ms: u32) -> i64 {
    i64::from(ms) * 1000
}

fn fade_in(samples: &mut [f32], len: usize) {
    for (i, pair) in samples
        .as_chunks_mut::<CHANNELS>()
        .0
        .iter_mut()
        .take(len)
        .enumerate()
    {
        let gain = ramp(i, len);
        pair.iter_mut().for_each(|s| *s *= gain);
    }
}

fn fade_out(samples: &mut [f32]) {
    let len = samples.len() / CHANNELS;
    for (i, pair) in samples.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
        let gain = 1.0 - ramp(i, len);
        pair.iter_mut().for_each(|s| *s *= gain);
    }
}

fn mean_square(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32
}

fn channel_mean_square(interleaved: &[f32], start: usize, end: usize, channel: usize) -> f32 {
    if end <= start {
        return 0.0;
    }
    let mut sum = 0.0f32;
    for i in start..end {
        let s = interleaved[i * CHANNELS + channel];
        sum += s * s;
    }
    sum / (end - start) as f32
}

impl PlayoutStream {
    pub fn new(config: PlayoutConfig) -> Result<Self, OpusError> {
        Ok(PlayoutStream {
            decoder: OpusDecoder::new()?,
            buffer: PacketBuffer::new(),
            jitter: JitterEstimator::new(
                ms_us(config.jitter_window_ms),
                ms_us(config.underrun_hold_ms),
                config.jitter_percentile,
            )
            .with_lone_underrun_hold(
                ms_us(config.lone_underrun_hold_ms),
                ms_us(config.lone_underrun_within_ms),
            )
            .with_burst_counted_with_underrun(config.burst_with_underrun),
            epoch: None,
            started: false,
            timeline: false,
            next_seq: 0,
            play_ts: 0,
            last_samples: DEFAULT_FRAME,
            last_was_dtx: false,
            highest: None,
            held: None,
            held_payload: vec![0; MAX_PAYLOAD].into_boxed_slice(),
            mode: Mode::Idle,
            comfort: false,
            conceal_run: 0,
            faded: false,
            fade_out_pending: false,
            waiting_samples: 0,
            waiting_frames: 0,
            waiting_position: 0,
            silence_from: None,
            silence_played: 0,
            target_us: ms_us(config.initial_target_ms),
            natural_target_us: ms_us(config.initial_target_ms),
            hold_us: 0,
            hold_refused_since_us: None,
            delay_us: 0,
            over_since_us: None,
            last_drop_us: i64::MIN / 2,
            silence_threshold: 10f32.powf(config.silence_threshold_dbfs / 10.0),
            last_loss_us: None,
            accelerate_since_us: None,
            accelerating: false,
            accelerate_from: 0,
            expand_from: 0,
            stretch_threshold: 10f32.powf(config.stretch_low_energy_dbfs / 10.0),
            analysis: Analysis::new(),
            history: vec![0.0; HISTORY * CHANNELS].into_boxed_slice(),
            history_len: 0,
            plc_template: vec![0.0; CHANNELS * MAX_LAG].into_boxed_slice(),
            plc_active: [false; CHANNELS],
            plc_lag: [0; CHANNELS],
            plc_phase: [0; CHANNELS],
            plc_gain: [1.0; CHANNELS],
            plc_tmpl_energy: [0.0; CHANNELS],
            merge_pending: [false; CHANNELS],
            merge_extended: [false; CHANNELS],
            pre_conceal_energy: [0.0; CHANNELS],
            last_pull_us: None,
            gap_ended_us: None,
            pull_now_us: 0,
            pull_lead_us: 0,
            pull_us: 0,
            after_gap_until: None,
            stale_underruns: [None; REBASE_UNDERRUNS - 1],
            rebased: false,
            output: vec![0.0; OUTPUT_CAPACITY * CHANNELS].into_boxed_slice(),
            output_pos: 0,
            output_len: 0,
            produced: 0,
            segments: [Segment::default(); SEGMENTS],
            segment_count: 0,
            played: None,
            events: vec![
                FrameEvent {
                    position: 0,
                    samples: 0,
                    kind: FrameKind::Silence,
                    timestamp: None,
                    delay_ms: None,
                    spliced: 0,
                };
                EVENTS
            ]
            .into_boxed_slice(),
            events_head: 0,
            events_len: 0,
            counters: Counters::default(),
            config,
        })
    }

    pub fn config(&self) -> &PlayoutConfig {
        &self.config
    }

    /// The full sequence number of a 16 bit one from the wire: the one nearest the highest so far.
    pub fn unwrap_seq(&self, seq: u16) -> u64 {
        let Some(highest) = self.highest else {
            // Room below for packets reordered before the first.
            return (1 << 16) + u64::from(seq);
        };
        let delta = i64::from(seq.wrapping_sub(highest.seq as u16) as i16);
        (highest.seq as i64 + delta).max(0) as u64
    }

    fn time_us(&mut self, at: Instant) -> i64 {
        let epoch = *self.epoch.get_or_insert(at);
        match at.checked_duration_since(epoch) {
            Some(after) => after.as_micros() as i64,
            None => -(epoch.duration_since(at).as_micros() as i64),
        }
    }

    pub fn stats(&self) -> PlayoutStats {
        let c = &self.counters;
        PlayoutStats {
            packets_received: c.received,
            lost: c.lost,
            fec_recovered: c.fec_recovered,
            concealed_ms: samples_ms(c.concealed),
            late_dropped: c.late,
            duplicates: c.duplicates,
            discarded: c.discarded,
            current_delay_ms: self.delay_us as f32 / 1000.0,
            target_delay_ms: self.target_us as f32 / 1000.0,
            jitter_ms: self.jitter.lateness_us() as f32 / 1000.0,
            frames_dropped: c.frames_dropped,
            dropped_ms: samples_ms(c.dropped),
            frames_inserted: c.frames_inserted,
            inserted_ms: samples_ms(c.inserted),
            silence_removed_ms: samples_ms(c.silence_removed),
            silence_added_ms: samples_ms(c.silence_added),
            comfort_ms: samples_ms(c.comfort),
            underruns: c.underruns,
            restarts: c.restarts,
            periods_removed: c.periods_removed,
            accelerated_ms: samples_ms(c.accelerated),
            periods_repeated: c.periods_repeated,
            expanded_ms: samples_ms(c.expanded),
            stretch_refused: c.stretch_refused,
            catch_ups: c.catch_ups,
            caught_up_ms: samples_ms(c.caught_up),
            pull_gaps: c.pull_gaps,
            gap_packets: c.gap_packets,
            rebases: c.rebases,
            hold_ms: (self.target_us - self.natural_target_us).max(0) as f32 / 1000.0,
        }
    }

    /// A floor under the target delay that the jitter does not ask for: a stream's sound held to
    /// its picture. The delay is lifted to it by time-scaling and silence, never by a gap, and
    /// comes back down by the same once it is let go (`Duration::ZERO`). At most a second. Takes
    /// effect from the next frame made.
    pub fn set_hold(&mut self, at_least: Duration) {
        let hold = i64::try_from(at_least.as_micros())
            .unwrap_or(i64::MAX)
            .min(MAX_HOLD_US);
        if hold != self.hold_us {
            self.hold_us = hold;
            self.target_us = self.natural_target_us.max(hold);
        }
    }

    /// The first sample the last pull handed out, when it was on the sender's timeline: `None`
    /// for silence and comfort noise, concealment while waiting for a late packet, concealment
    /// past its fade, and before the first pull.
    pub fn played(&self) -> Option<PlayedSample> {
        self.played
    }

    /// The unwrapped RTP timestamp of the output buffer's sample at `position`.
    fn timeline_at(&self, position: usize) -> Option<i64> {
        let segment = self.segments[..self.segment_count]
            .iter()
            .find(|s| position >= s.offset && position < s.offset + s.len)?;
        let into = (position - segment.offset) * segment.input / segment.len;
        Some(segment.ts? + into as i64)
    }

    /// The last stretch recorded in the output buffer.
    fn last_segment(&mut self) -> Option<&mut Segment> {
        self.segment_count
            .checked_sub(1)
            .map(|last| &mut self.segments[last])
    }

    /// The oldest frame event not read yet. The stream keeps the last 128.
    pub fn next_event(&mut self) -> Option<FrameEvent> {
        if self.events_len == 0 {
            return None;
        }
        let event = self.events[self.events_head];
        self.events_head = (self.events_head + 1) % EVENTS;
        self.events_len -= 1;
        Some(event)
    }

    fn push_event(&mut self, event: FrameEvent) {
        if self.events_len == EVENTS {
            self.events_head = (self.events_head + 1) % EVENTS;
            self.events_len -= 1;
        }
        self.events[(self.events_head + self.events_len) % EVENTS] = event;
        self.events_len += 1;
    }

    // ---- Packets in ------------------------------------------------------------------------

    /// Takes one packet as it came off the network at `arrival`.
    pub fn insert(&mut self, packet: Packet<'_>, arrival: Instant) -> Insert {
        let arrival_us = self.time_us(arrival);
        let samples = match packet_samples(packet.payload) {
            Ok(samples) if (MIN_FRAME_SAMPLES..=MAX_PACKET_SAMPLES).contains(&samples) => samples,
            _ => {
                self.counters.discarded += 1;
                return Insert::Invalid;
            }
        };
        if packet.payload.len() > MAX_PAYLOAD {
            self.counters.discarded += 1;
            return Insert::Invalid;
        }
        if let Some(highest) = self.highest {
            if self.is_jump(
                highest.seq,
                highest.ts as u32,
                highest.arrival_us,
                &packet,
                arrival_us,
            ) {
                return self.hold_or_restart(packet, arrival_us);
            }
            if self.held.take().is_some() {
                self.counters.discarded += 1;
            }
        }
        self.accept(packet, samples, arrival_us)
    }

    /// Whether `packet` is further from the reference packet than a sender that kept going could
    /// be: in sequence numbers, or in timestamp against arrival time.
    fn is_jump(
        &self,
        seq: u64,
        timestamp: u32,
        arrival_us: i64,
        packet: &Packet<'_>,
        packet_arrival_us: i64,
    ) -> bool {
        let jump_us = ms_us(self.config.restart_jump_ms);
        let limit = jump_us / samples_us(self.last_samples).max(1);
        let seq_delta = packet.seq as i64 - seq as i64;
        let ts_delta_us = ts_us(i64::from(packet.timestamp.wrapping_sub(timestamp) as i32));
        let arrival_delta_us = packet_arrival_us - arrival_us;
        seq_delta.abs() > limit || (ts_delta_us - arrival_delta_us).abs() > jump_us
    }

    fn hold_or_restart(&mut self, packet: Packet<'_>, arrival_us: i64) -> Insert {
        if let Some(held) = self.held {
            if !self.is_jump(
                held.seq,
                held.timestamp,
                held.arrival_us,
                &packet,
                arrival_us,
            ) {
                self.restart();
                let payload = std::mem::take(&mut self.held_payload);
                let first = Packet {
                    seq: held.seq,
                    timestamp: held.timestamp,
                    marker: held.marker,
                    payload: &payload[..held.len],
                };
                if let Ok(samples) = packet_samples(first.payload) {
                    self.accept(first, samples, held.arrival_us);
                }
                self.held_payload = payload;
                if let Ok(samples) = packet_samples(packet.payload) {
                    self.accept(packet, samples, arrival_us);
                }
                return Insert::Restarted;
            }
            self.counters.discarded += 1;
        }
        self.held_payload[..packet.payload.len()].copy_from_slice(packet.payload);
        self.held = Some(Held {
            seq: packet.seq,
            timestamp: packet.timestamp,
            marker: packet.marker,
            len: packet.payload.len(),
            arrival_us,
        });
        Insert::Held
    }

    /// Drops everything of the sender's old run: its packets, its jitter window and, after a fade
    /// of what was playing, the decoder's state. The new run's timestamps relate to arrival times
    /// differently, so the window starts empty and the target goes back to the initial one for
    /// its first second.
    fn restart(&mut self) {
        self.buffer.clear();
        self.jitter.reset();
        self.highest = None;
        self.held = None;
        self.started = false;
        self.timeline = false;
        let audible = match self.mode {
            Mode::Playing | Mode::Waiting => !self.faded,
            Mode::Silent => self.comfort && !self.faded,
            Mode::Idle => false,
        };
        if audible {
            self.fade_out_pending = true;
        } else {
            self.decoder.reset();
        }
        self.mode = Mode::Idle;
        self.comfort = false;
        self.faded = false;
        self.conceal_run = 0;
        self.reset_plc_fallback();
        self.waiting_samples = 0;
        self.waiting_frames = 0;
        self.silence_from = None;
        self.last_was_dtx = false;
        self.last_samples = DEFAULT_FRAME;
        self.over_since_us = None;
        self.stop_accelerating();
        self.last_loss_us = None;
        self.stale_underruns = [None; REBASE_UNDERRUNS - 1];
        self.rebased = false;
        self.counters.restarts += 1;
    }

    fn accept(&mut self, packet: Packet<'_>, samples: usize, arrival_us: i64) -> Insert {
        let ts = match self.highest {
            Some(highest) => {
                highest.ts + i64::from(packet.timestamp.wrapping_sub(highest.ts as u32) as i32)
            }
            None => i64::from(packet.timestamp),
        };
        let seq = packet.seq;
        if self.timeline && seq < self.next_seq {
            if self.buffer.passed_state(seq) == SlotState::Played {
                self.counters.duplicates += 1;
                return Insert::Duplicate;
            }
            self.counters.late += 1;
            self.counters.received += 1;
            self.record_transit(arrival_us, ts, false);
            return Insert::Late;
        }
        if self.started && seq >= self.next_seq + crate::buffer::SLOTS as u64 {
            self.counters.discarded += 1;
            return Insert::TooFarAhead;
        }
        match self.buffer.store(seq, ts, samples as u32, packet.payload) {
            Ok(()) => {}
            Err(Refused::Duplicate) => {
                self.counters.duplicates += 1;
                return Insert::Duplicate;
            }
            Err(Refused::Occupied) => {
                self.counters.discarded += 1;
                return Insert::TooFarAhead;
            }
        }
        self.counters.received += 1;
        if self.highest.is_none_or(|highest| seq > highest.seq) {
            self.highest = Some(Highest {
                seq,
                ts,
                arrival_us,
            });
        }
        if !self.started {
            self.started = true;
            self.next_seq = seq;
        } else if !self.timeline && seq < self.next_seq {
            self.next_seq = seq;
        }
        let underrun = self.mode == Mode::Waiting && seq == self.next_seq;
        self.record_transit(arrival_us, ts, underrun);
        Insert::Buffered
    }

    fn record_transit(&mut self, arrival_us: i64, ts: i64, underrun: bool) {
        if self.came_across_a_gap(arrival_us) {
            self.counters.gap_packets += 1;
            return;
        }
        self.jitter
            .record(arrival_us, arrival_us - ts_us(ts), underrun);
        self.refresh_target(arrival_us);
    }

    /// Whether a packet that came at `arrival_us` came across a gap in the pulls: while the
    /// stream had not been pulled for more than `PULL_GAP_US` (its arrival stamped within the
    /// gap), or in the burst within `GAP_BURST_US` after the pull that ended one. A receiver
    /// that stalled reads late what the network delivered on time; that lateness is its own.
    fn came_across_a_gap(&self, arrival_us: i64) -> bool {
        let within = self
            .last_pull_us
            .is_some_and(|last| arrival_us - last > PULL_GAP_US);
        let burst = self
            .gap_ended_us
            .is_some_and(|end| arrival_us >= end && arrival_us <= end + GAP_BURST_US);
        within || burst
    }

    /// The target from the jitter window's figures, with the floor that holds at `now` (on the
    /// arrival clock).
    fn refresh_target(&mut self, now: i64) {
        let mut estimate = self.jitter.lateness_us();
        if self.config.raise_target_on_underrun {
            estimate = estimate.max(self.jitter.underrun_lateness_us());
        }
        estimate += self.pull_us;
        if self.jitter.span_us() < WARMUP_US && !self.rebased {
            estimate = estimate.max(ms_us(self.config.initial_target_ms));
        }
        self.natural_target_us = self.natural_target_of(estimate, now);
        self.target_us = self.natural_target_us.max(self.hold_us);
    }

    /// The target an estimate makes, with the floors that hold at `now` (on the arrival clock),
    /// the hold's included.
    fn target_of(&self, estimate: i64, now: i64) -> i64 {
        self.natural_target_of(estimate, now).max(self.hold_us)
    }

    /// The target an estimate makes without the hold, with the floor that holds at `now`.
    fn natural_target_of(&self, estimate: i64, now: i64) -> i64 {
        let mut floor = ms_us(self.config.min_target_ms);
        if self
            .last_loss_us
            .is_some_and(|at| now - at < ms_us(self.config.jitter_window_ms))
        {
            floor = floor.max(ms_us(self.config.min_target_with_loss_ms));
        }
        let ceiling = ms_us(self.config.max_target_ms);
        estimate.clamp(floor.min(ceiling), ceiling)
    }

    /// The arrival clock's time of a play time of the current pull.
    fn arrival_clock(&self, at: i64) -> i64 {
        at - self.pull_lead_us
    }

    /// A frame whose packet did not come in time, found at the play time `at`.
    fn note_loss(&mut self, at: i64) {
        self.counters.lost += 1;
        self.last_loss_us = Some(self.arrival_clock(at));
    }

    // ---- Samples out -----------------------------------------------------------------------

    /// Fills `out` (interleaved stereo, 48 kHz) with the stream's next samples. `play` is when
    /// the first of them plays; `now` is when the pull happens on the clock the packets' arrival
    /// times were read from (the callback's time: `play` less the output's latency). Always fills
    /// all of it; never blocks.
    pub fn pull(&mut self, out: &mut [f32], play: Instant, now: Instant) {
        let play_us = self.time_us(play);
        let now_us = self.time_us(now);
        if self
            .last_pull_us
            .is_some_and(|last| now_us - last > PULL_GAP_US)
        {
            self.gap_ended_us = Some(now_us);
            self.counters.pull_gaps += 1;
            self.after_gap_until = Some(now_us + PULL_GAP_US);
        }
        self.last_pull_us = Some(now_us);
        self.pull_now_us = play_us;
        self.pull_lead_us = play_us - now_us;
        let frames = out.len() / CHANNELS;
        self.pull_us = samples_us(frames);
        let mut done = 0;
        while done < frames {
            if self.output_pos == self.output_len {
                self.remember_output();
                self.produced += self.output_len as u64;
                self.output_pos = 0;
                self.output_len = 0;
                self.produce(play_us + samples_us(done));
            }
            if done == 0 {
                self.played = self.timeline_at(self.output_pos).map(|ts| PlayedSample {
                    timestamp: ts as u32,
                    plays_at: play,
                });
            }
            let n = (frames - done).min(self.output_len - self.output_pos);
            out[done * CHANNELS..(done + n) * CHANNELS].copy_from_slice(
                &self.output[self.output_pos * CHANNELS..(self.output_pos + n) * CHANNELS],
            );
            done += n;
            self.output_pos += n;
        }
        out[frames * CHANNELS..].fill(0.0);
    }

    /// Keeps the end of the output just handed out: the history expand repeats a period from.
    fn remember_output(&mut self) {
        let len = self.output_len;
        if len >= HISTORY {
            self.history
                .copy_from_slice(&self.output[(len - HISTORY) * CHANNELS..len * CHANNELS]);
            self.history_len = HISTORY;
            return;
        }
        let keep = self.history_len.min(HISTORY - len);
        let from = self.history_len - keep;
        self.history
            .copy_within(from * CHANNELS..self.history_len * CHANNELS, 0);
        self.history[keep * CHANNELS..(keep + len) * CHANNELS]
            .copy_from_slice(&self.output[..len * CHANNELS]);
        self.history_len = keep + len;
    }

    /// Makes the next stretch of output into the empty output buffer, at least one sample. `at`
    /// is when its first sample plays.
    fn produce(&mut self, at: i64) {
        self.segment_count = 0;
        // A floor held up by a loss falls back once the loss leaves the window.
        self.refresh_target(self.arrival_clock(at));
        if self.fade_out_pending {
            self.fade_out_pending = false;
            self.conceal_into(0, STEP);
            fade_out(&mut self.output[..STEP * CHANNELS]);
            self.commit(STEP, FrameKind::Silence, None, None, 0);
            self.decoder.reset();
            return;
        }
        match self.mode {
            Mode::Idle | Mode::Silent => {
                // Silence skips what passed by itself.
                self.after_gap_until = None;
                self.produce_silence(at);
            }
            Mode::Playing | Mode::Waiting => self.produce_timeline(at),
        }
    }

    fn base_us(&self) -> i64 {
        self.jitter.base_us().unwrap_or(0)
    }

    fn delay_of(&self, at: i64, ts: i64) -> i64 {
        self.arrival_clock(at) - ts_us(ts) - self.base_us()
    }

    fn produce_silence(&mut self, at: i64) {
        let head = if self.started {
            self.buffer.first_from(self.next_seq)
        } else {
            None
        };
        let Some(head) = head else {
            self.emit_silence(STEP);
            return;
        };
        let len = self.last_samples as i64;
        let mut missing = head.seq - self.next_seq;
        let mut start_ts = head.ts - missing as i64 * len;
        let mut due = ts_us(start_ts) + self.base_us() + self.target_us;
        // Frames lost in the silence whose whole play time has passed: nobody waits for them.
        while missing > 0 && due + samples_us(len as usize) <= self.arrival_clock(at) {
            self.note_loss(at);
            self.buffer.finish(self.next_seq, SlotState::Skipped);
            self.next_seq += 1;
            missing -= 1;
            start_ts += len;
            due = ts_us(start_ts) + self.base_us() + self.target_us;
        }
        let lead = us_samples(due - self.arrival_clock(at));
        if lead >= 1 {
            self.emit_silence((lead as usize).min(STEP));
            return;
        }
        if let Some(from) = self.silence_from.take() {
            let nominal = (start_ts - from).max(0) as u64;
            if self.silence_played > nominal {
                self.counters.silence_added += self.silence_played - nominal;
            } else {
                self.counters.silence_removed += nominal - self.silence_played;
            }
        }
        self.silence_played = 0;
        self.play_ts = start_ts;
        self.timeline = true;
        self.mode = Mode::Playing;
        self.produce_timeline(at);
    }

    /// Comfort noise or silence for the sender's silence.
    fn emit_silence(&mut self, len: usize) {
        let comfort = self.mode == Mode::Silent && self.comfort && !self.faded;
        if comfort {
            // The decoder makes comfort noise 10 ms at a time. The step before the next talk spurt
            // is cut short so the spurt starts on time; a cut in comfort noise is not heard.
            self.conceal_into(0, STEP);
        } else {
            self.output[..len * CHANNELS].fill(0.0);
        }
        if self.mode == Mode::Silent {
            self.counters.comfort += len as u64;
            self.silence_played += len as u64;
        }
        let kind = if comfort {
            FrameKind::Comfort
        } else {
            FrameKind::Silence
        };
        self.commit(len, kind, None, None, 0);
    }

    fn enter_silence(&mut self) {
        if self.mode == Mode::Waiting {
            // What looked like a late packet was the sender's silence.
            self.counters.concealed -= self.waiting_samples;
            self.counters.inserted -= self.waiting_samples;
            self.counters.frames_inserted -= self.waiting_frames;
            self.counters.comfort += self.waiting_samples;
            self.silence_played = self.waiting_samples;
        } else {
            self.silence_played = 0;
        }
        self.waiting_samples = 0;
        self.waiting_frames = 0;
        self.silence_from = Some(self.play_ts);
        self.comfort = !self.faded;
        self.conceal_run = 0;
        self.reset_plc_fallback();
        self.over_since_us = None;
        self.stop_accelerating();
        self.mode = Mode::Silent;
    }

    fn produce_timeline(&mut self, at: i64) {
        let after_gap = self
            .after_gap_until
            .is_some_and(|until| self.arrival_clock(at) <= until);
        if let Some(head) = self.buffer.get(self.next_seq) {
            if head.ts > self.play_ts {
                // The next sequence number with a later timestamp: the sender was silent.
                self.enter_silence();
                self.produce_silence(at);
                return;
            }
            if self.mode == Mode::Waiting {
                self.counters.underruns += 1;
                self.underrun_over_target(at);
            }
            self.end_waiting();
            self.play_frames(at);
            return;
        }
        match self.buffer.first_from(self.next_seq + 1) {
            Some(later) => {
                let missing = later.seq - self.next_seq;
                if later.ts > self.play_ts + missing as i64 * self.last_samples as i64 {
                    // Packets lost around a silence: concealed when the silence ends.
                    self.enter_silence();
                    self.produce_silence(at);
                    return;
                }
                let covered = self.lost_while_waiting(at, missing);
                self.end_waiting();
                let mut missing = missing - covered;
                if after_gap {
                    self.after_gap_until = None;
                    missing -= self.skip_passed(at, missing);
                    if missing == 0 {
                        self.play_frames(at);
                        return;
                    }
                }
                self.conceal_lost(at, later.seq, later.ts, missing);
            }
            None if self.last_was_dtx => {
                self.enter_silence();
                self.produce_silence(at);
            }
            None => self.insert_waiting(),
        }
    }

    /// The stream ran dry and the packet it waited for has come, at play time `at`. With the
    /// delay reading more than the accelerate threshold over the target, this is one more of the
    /// underruns that say the window's base is stale; with enough of them close together the
    /// window starts afresh.
    fn underrun_over_target(&mut self, at: i64) {
        if !self.config.rebase_on_underruns {
            return;
        }
        let excess = self.delay_of(at, self.play_ts) - self.target_us;
        if excess <= ms_us(self.config.accelerate_above_target_ms) {
            return;
        }
        let now = self.arrival_clock(at);
        let oldest = self.stale_underruns[0];
        if self.stale_underruns.iter().all(Option::is_some)
            && oldest.is_some_and(|oldest| now - oldest <= REBASE_WITHIN_US)
        {
            self.rebase(now);
            return;
        }
        self.stale_underruns.rotate_left(1);
        self.stale_underruns[REBASE_UNDERRUNS - 2] = Some(now);
    }

    /// Starts the jitter window afresh, its base the newest packet's transit (the packet that
    /// just ended the underrun, or one after it): the old base belongs to a path that is gone.
    /// The target follows the new window from its first packet, and accelerating an empty buffer
    /// stops.
    fn rebase(&mut self, now: i64) {
        self.jitter.reset();
        self.rebased = true;
        if let Some(highest) = self.highest {
            self.jitter.record(
                highest.arrival_us,
                highest.arrival_us - ts_us(highest.ts),
                false,
            );
        }
        self.refresh_target(now);
        self.stale_underruns = [None; REBASE_UNDERRUNS - 1];
        self.over_since_us = None;
        self.stop_accelerating();
        self.counters.rebases += 1;
    }

    /// After a gap in the pulls (the output went away, or the receiver stalled, while its
    /// packets were dropped): the lost frames at the play position whose whole play time, at the
    /// target delay, has already passed, up to `missing`, are skipped at once, as silence skips
    /// them; concealing them one by one would hold live audio back by as long as the gap. Returns
    /// how many were skipped.
    fn skip_passed(&mut self, at: i64, missing: u64) -> u64 {
        let len = self.last_samples;
        let from = self.play_ts;
        let mut skipped = 0;
        while skipped < missing
            && ts_us(self.play_ts) + self.base_us() + self.target_us + samples_us(len)
                <= self.arrival_clock(at)
        {
            self.note_loss(at);
            self.buffer.finish(self.next_seq, SlotState::Skipped);
            self.next_seq += 1;
            self.play_ts += len as i64;
            skipped += 1;
        }
        if skipped > 0 {
            self.push_event(FrameEvent {
                position: self.produced,
                samples: (skipped * len as u64) as u32,
                kind: FrameKind::Skipped,
                timestamp: Some(from),
                delay_ms: None,
                spliced: 0,
            });
        }
        skipped
    }

    fn end_waiting(&mut self) {
        self.waiting_samples = 0;
        self.waiting_frames = 0;
        self.mode = Mode::Playing;
    }

    /// Concealment while the next packet is late and nothing after it came: the delay grows.
    /// Waiting ended with a later packet: the frames before it were lost, not late. The
    /// concealment already played while waiting stands for them, all but the last (which the
    /// later packet may rebuild with FEC), so that loss does not lengthen the delay. Returns the
    /// lost frames it stood for.
    fn lost_while_waiting(&mut self, at: i64, missing: u64) -> u64 {
        if self.mode != Mode::Waiting {
            return 0;
        }
        let len = self.last_samples as u64;
        let covered = (self.waiting_samples / len).min(missing - 1);
        for i in 0..covered {
            self.push_event(FrameEvent {
                position: self.waiting_position + i * len,
                samples: len as u32,
                kind: FrameKind::Concealed,
                timestamp: Some(self.play_ts),
                delay_ms: None,
                spliced: 0,
            });
            self.note_loss(at);
            self.buffer.finish(self.next_seq, SlotState::Skipped);
            self.next_seq += 1;
            self.play_ts += len as i64;
        }
        let samples = covered * len;
        self.counters.inserted -= samples;
        self.counters.frames_inserted -= samples / STEP as u64;
        covered
    }

    fn insert_waiting(&mut self) {
        if self.waiting_samples == 0 {
            self.waiting_position = self.produced;
        }
        self.mode = Mode::Waiting;
        self.over_since_us = None;
        self.stop_accelerating();
        self.conceal_step(STEP, FrameKind::Inserted, None, None);
        self.waiting_samples += STEP as u64;
        self.waiting_frames += 1;
        self.counters.inserted += STEP as u64;
        self.counters.frames_inserted += 1;
    }

    /// The next frame is lost and a later one is here: FEC from the packet right after it when it
    /// carries some, concealment otherwise. The play position moves on.
    fn conceal_lost(&mut self, at: i64, later_seq: u64, later_ts: i64, missing: u64) {
        let len = self.last_samples;
        let delay = self.delay_of(at, self.play_ts);
        self.delay_us = delay;
        let follows = missing == 1 && later_ts == self.play_ts + len as i64;
        if follows && packet_has_fec(self.buffer.payload(later_seq)) {
            let (output, buffer) = (&mut self.output, &self.buffer);
            let recovered = self
                .decoder
                .recover(buffer.payload(later_seq), &mut output[..len * CHANNELS]);
            if recovered == Ok(len) {
                self.counters.fec_recovered += 1;
                self.conceal_run = 0;
                if self.faded {
                    fade_in(&mut self.output[..len * CHANNELS], FADE_IN);
                    self.faded = false;
                    self.reset_plc_fallback();
                } else {
                    self.apply_merge(0, len, false);
                }
                self.commit(
                    len,
                    FrameKind::Recovered,
                    Some(self.play_ts),
                    Some(delay),
                    0,
                );
            } else {
                self.conceal_step(len, FrameKind::Concealed, Some(self.play_ts), Some(delay));
            }
        } else {
            self.conceal_step(len, FrameKind::Concealed, Some(self.play_ts), Some(delay));
        }
        self.note_loss(at);
        self.buffer.finish(self.next_seq, SlotState::Skipped);
        self.next_seq += 1;
        self.play_ts += len as i64;
    }

    /// `len` samples of concealment at the start of the output buffer, faded to silence once
    /// concealment has gone on long enough, and silence after that (the decoder rests).
    fn conceal_step(&mut self, len: usize, kind: FrameKind, ts: Option<i64>, delay: Option<i64>) {
        let silent = self.faded;
        if silent {
            self.output[..len * CHANNELS].fill(0.0);
        } else {
            self.conceal_with_fallback(0, len);
            let fade_after =
                self.config.conceal_fade_after_ms as usize * SAMPLE_RATE as usize / 1000;
            if self.conceal_run >= fade_after {
                fade_out(&mut self.output[..len * CHANNELS]);
                self.faded = true;
                self.reset_plc_fallback();
            }
        }
        self.conceal_run += len;
        self.counters.concealed += len as u64;
        self.commit(len, kind, ts, delay, 0);
        if silent && let Some(segment) = self.last_segment() {
            // Silence in place of lost frames plays nothing of the sender's.
            segment.ts = None;
        }
    }

    fn reset_plc_fallback(&mut self) {
        self.plc_active = [false; CHANNELS];
        self.plc_tmpl_energy = [0.0; CHANNELS];
        self.merge_pending = [false; CHANNELS];
        self.merge_extended = [false; CHANNELS];
        self.pre_conceal_energy = [0.0; CHANNELS];
    }

    /// Runs libopus concealment so its internal decoder state advances normally, then checks each
    /// channel independently for a sudden energy collapse (such as CELT's LPC explosion-guard
    /// zeroing or Hybrid/SILK PLC collapse). Any collapsed audible channel is replaced in the PCM
    /// domain by pitch-synchronous overlap-add from recent history with a gentle decay, and
    /// flagged so the next real frame crossfades cleanly out of it.
    fn conceal_with_fallback(&mut self, offset: usize, len: usize) {
        self.conceal_into(offset, len);
        if len == 0 {
            return;
        }
        let (before_out, after_out) = self.output.split_at_mut(offset * CHANNELS);
        let hist: &[f32] = if offset == 0 {
            &self.history[..self.history_len * CHANNELS]
        } else {
            let take = offset.min(HISTORY);
            &before_out[(offset - take) * CHANNELS..]
        };
        let hist_len = hist.len() / CHANNELS;
        let conceal_run = self.conceal_run;
        let silence_threshold = self.silence_threshold;

        for c in 0..CHANNELS {
            let last_10ms = channel_mean_square(hist, hist_len.saturating_sub(STEP), hist_len, c);
            let last_5ms =
                channel_mean_square(hist, hist_len.saturating_sub(STEP / 2), hist_len, c);

            if conceal_run == 0 {
                self.pre_conceal_energy[c] = if last_5ms > silence_threshold {
                    last_10ms
                } else {
                    0.0
                };
                self.plc_active[c] = false;
                self.merge_extended[c] = false;
            }

            let mut entry_fade = false;
            let mut entry_pitched = false;

            if !self.plc_active[c] {
                if hist_len < MIN_FRAME_SAMPLES
                    || last_5ms <= silence_threshold
                    || last_10ms <= silence_threshold
                {
                    continue;
                }
                let plc_tail_ms = channel_mean_square(after_out, len / 2, len, c);
                let expected_pre = if conceal_run > 0
                    && self.pre_conceal_energy[c] > silence_threshold
                {
                    self.pre_conceal_energy[c]
                        * PLC_EXPECTED_ENERGY_DECAY.powf(conceal_run as f32 / DEFAULT_FRAME as f32)
                } else {
                    0.0
                };
                let collapsed = plc_tail_ms < last_10ms * PLC_COLLAPSE_RATIO
                    || (expected_pre > silence_threshold
                        && plc_tail_ms < expected_pre * PLC_COLLAPSE_RATIO);
                if !collapsed {
                    continue;
                }

                // Choose a pitch-synchronous period from this channel's history, falling back to a
                // ~10 ms period when the signal is unpitched or weakly correlated.
                let max_lag = (hist_len / 2).min(MAX_LAG);
                let (mut lag, mut pitched) = if max_lag >= MIN_LAG {
                    self.analysis.load_channel(hist, c);
                    match self.analysis.period(hist_len, Shape::Before, max_lag) {
                        Some(period) if period.correlation >= PLC_MIN_CORRELATION => {
                            (period.lag, true)
                        }
                        _ => (PLC_FALLBACK_LAG.min(hist_len), false),
                    }
                } else {
                    (PLC_FALLBACK_LAG.min(hist_len), false)
                };

                // Build a click-free periodic template from the tail of history by overlap-adding
                // the segment preceding the period into the end of the period. If a short pitch
                // period landed in a momentary quiet dip at the end of history, widen to the
                // ~10 ms fallback period so the template preserves the recent energy level.
                let build_template = |tmpl_all: &mut [f32], lag: usize| -> f32 {
                    let tmpl = &mut tmpl_all[c * MAX_LAG..c * MAX_LAG + lag];
                    for (k, slot) in tmpl.iter_mut().enumerate() {
                        *slot = hist[(hist_len - lag + k) * CHANNELS + c];
                    }
                    let overlap = (lag / 2).min(PLC_MAX_OVERLAP).min(hist_len - lag);
                    for j in 0..overlap {
                        let g = ramp(j, overlap);
                        let b = hist[(hist_len - overlap + j) * CHANNELS + c];
                        let a = hist[(hist_len - lag - overlap + j) * CHANNELS + c];
                        tmpl[lag - overlap + j] = b * (1.0 - g) + a * g;
                    }
                    mean_square(tmpl)
                };

                let mut tmpl_energy = build_template(&mut self.plc_template, lag);
                let fallback_lag = PLC_FALLBACK_LAG.min(hist_len);
                if tmpl_energy < last_10ms * 0.25 && lag != fallback_lag {
                    lag = fallback_lag;
                    pitched = false;
                    tmpl_energy = build_template(&mut self.plc_template, lag);
                }

                // If fallback activated on a later frame of a burst after libopus had already
                // decayed far below the pre-loss level, match the template gain gently toward the
                // expected pre-loss decay envelope (capped at +12 dB and below full scale) so the
                // burst stays audible without clipping.
                let mut init_gain = 1.0f32;
                if expected_pre > silence_threshold && tmpl_energy > silence_threshold {
                    let target_energy = expected_pre.max(last_10ms);
                    if tmpl_energy < target_energy * 0.5 {
                        init_gain = (target_energy / tmpl_energy).sqrt().min(4.0);
                        let peak = self.plc_template[c * MAX_LAG..c * MAX_LAG + lag]
                            .iter()
                            .fold(0.0f32, |m, s| m.max(s.abs()));
                        if peak > 1e-6 {
                            init_gain = init_gain.min(0.99 / peak).max(1.0);
                        }
                    }
                }

                self.plc_active[c] = true;
                self.plc_lag[c] = lag;
                self.plc_phase[c] = 0;
                self.plc_gain[c] = init_gain;
                self.plc_tmpl_energy[c] = tmpl_energy;
                entry_fade = true;
                entry_pitched = pitched;
            }

            let lag = self.plc_lag[c];
            let tmpl = &self.plc_template[c * MAX_LAG..c * MAX_LAG + lag];
            let mut phase = self.plc_phase[c];
            let mut gain = self.plc_gain[c];

            if entry_fade {
                let edge = PLC_ENTRY_FADE.min(len);
                let orig_entry_ms = channel_mean_square(after_out, 0, edge, c);
                let orig_entry_active = orig_entry_ms > last_10ms * 0.1;
                for i in 0..len {
                    let synth = tmpl[phase] * gain;
                    phase += 1;
                    if phase == lag {
                        phase = 0;
                    }
                    gain *= PLC_STEP_DECAY;
                    let dst = &mut after_out[i * CHANNELS + c];
                    if i < edge {
                        if orig_entry_active {
                            let g = ramp(i, edge);
                            *dst = *dst * (1.0 - g) + synth * g;
                        } else if !entry_pitched && i < hist_len {
                            let g = ramp(i, edge);
                            let mirror = hist[(hist_len - 1 - i) * CHANNELS + c];
                            *dst = mirror * (1.0 - g) + synth * g;
                        } else {
                            *dst = synth;
                        }
                    } else {
                        *dst = synth;
                    }
                }
            } else {
                for i in 0..len {
                    after_out[i * CHANNELS + c] = tmpl[phase] * gain;
                    phase += 1;
                    if phase == lag {
                        phase = 0;
                    }
                    gain *= PLC_STEP_DECAY;
                }
            }

            self.plc_phase[c] = phase;
            self.plc_gain[c] = gain;
            self.merge_pending[c] = true;
        }
    }

    /// Crossfades the extrapolated continuation of any fallback-synthesized concealment channels
    /// into the start of a newly decoded or FEC-recovered frame, eliminating both boundary clicks
    /// and libopus's zeroed 2.5 ms MDCT overlap notch. If the first real non-DTX frame after a
    /// zeroed burst still decodes collapsed (due to CELT inter-frame band-energy prediction from
    /// zeroed state), bridges that single frame and merges on the next frame.
    fn apply_merge(&mut self, offset: usize, samples: usize, dtx: bool) {
        for c in 0..CHANNELS {
            if !self.merge_pending[c] {
                self.plc_active[c] = false;
                self.merge_extended[c] = false;
                continue;
            }
            let lag = self.plc_lag[c];
            if lag == 0 || samples == 0 {
                self.merge_pending[c] = false;
                self.plc_active[c] = false;
                self.merge_extended[c] = false;
                continue;
            }

            let expected_ms = self.plc_tmpl_energy[c] * self.plc_gain[c] * self.plc_gain[c];
            let decoded_tail_ms =
                channel_mean_square(&self.output, offset + samples / 2, offset + samples, c);
            if !dtx
                && !self.merge_extended[c]
                && expected_ms > self.silence_threshold
                && decoded_tail_ms < expected_ms * PLC_COLLAPSE_RATIO
            {
                let tmpl = &self.plc_template[c * MAX_LAG..c * MAX_LAG + lag];
                let mut phase = self.plc_phase[c];
                let mut gain = self.plc_gain[c];
                for i in 0..samples {
                    self.output[(offset + i) * CHANNELS + c] = tmpl[phase] * gain;
                    phase += 1;
                    if phase == lag {
                        phase = 0;
                    }
                    gain *= PLC_STEP_DECAY;
                }
                self.plc_phase[c] = phase;
                self.plc_gain[c] = gain;
                self.merge_extended[c] = true;
                self.plc_active[c] = false;
                continue;
            }

            self.merge_pending[c] = false;
            self.plc_active[c] = false;
            self.merge_extended[c] = false;
            let merge_len = PLC_MERGE.min(samples);
            let tmpl = &self.plc_template[c * MAX_LAG..c * MAX_LAG + lag];
            let mut phase = self.plc_phase[c];
            let mut gain = self.plc_gain[c];
            for i in 0..merge_len {
                let cont = tmpl[phase] * gain;
                phase += 1;
                if phase == lag {
                    phase = 0;
                }
                gain *= PLC_STEP_DECAY;
                let g = ramp(i, merge_len);
                let dst = &mut self.output[(offset + i) * CHANNELS + c];
                *dst = cont * (1.0 - g) + *dst * g;
            }
        }
    }

    /// The decoder's concealment for `len` samples into the output buffer from `offset` (both
    /// multiples of 2.5 ms; libopus may make less per call than asked).
    fn conceal_into(&mut self, offset: usize, len: usize) {
        let mut done = 0;
        while done < len {
            let ask = (len - done).min(DEFAULT_FRAME);
            let from = (offset + done) * CHANNELS;
            match self
                .decoder
                .conceal(&mut self.output[from..from + ask * CHANNELS])
            {
                Ok(made) if made > 0 => done += made,
                _ => {
                    self.output[from..(offset + len) * CHANNELS].fill(0.0);
                    return;
                }
            }
        }
    }

    /// Plays the packet at the play position, and moves the delay toward the target: by
    /// silence taken out or added when the frame is silent; in speech by a pitch period taken
    /// out or repeated, and when the audio has no clean period and the delay has been far too
    /// long for a while, by a dropped frame. A delay far beyond the target jumps to it.
    fn play_frames(&mut self, at: i64) {
        let Some(first) = self.decode_next(at, 0) else {
            return;
        };
        let excess = first.delay_us - self.target_us;
        if excess > ms_us(self.config.catch_up_above_target_ms) && self.catch_up(at, first) {
            return;
        }
        if self.last_was_dtx {
            self.over_since_us = None;
            self.stop_accelerating();
            self.commit_decoded(&first, 0);
            self.output_len = first.samples;
            return;
        }
        if first.energy < self.silence_threshold {
            self.over_since_us = None;
            // Silence moves the delay a frame at a time and never below the target: a silent frame
            // goes when the delay stays at or above the target without it, silence is added when
            // the delay is under the target (by more than the tolerance).
            if excess >= samples_us(first.samples) {
                if let Some(next) = self.decode_contiguous(at, first) {
                    self.counters.silence_removed += first.samples as u64;
                    let frames = [first, next];
                    self.splice_out(&frames, 0);
                    return;
                }
            } else if excess < -SILENCE_TOLERANCE_US {
                self.commit_decoded(&first, 0);
                let len = self.last_samples;
                self.conceal_into(first.samples, len);
                self.counters.silence_added += len as u64;
                let position = first.samples;
                self.commit_at(position, len, FrameKind::Comfort, None, None, 0);
                self.output_len = first.samples + len;
                return;
            }
            // Within a frame of the target: time-scaling (any period will do in silence).
        }
        {
            let mut frames = [Decoded::default(); LOOKAHEAD_FRAMES];
            frames[0] = first;
            let mut count = 1;
            if self.config.time_stretch {
                // Time-scaling may go by the delay as of the pull this frame starts in: a packet
                // that comes during a pull is not inserted before the next, so a frame that starts
                // partway into a pull has that much less margin. Accelerate stops short of it;
                // expand makes up for it, the delay itself being under the target too (a talk
                // spurt starts at the target wherever a pull begins).
                let (margin, short) = if self.config.stretch_from_pull_start {
                    let margin = excess - (at - self.pull_now_us);
                    let below = -ms_us(self.config.expand_below_target_ms);
                    (margin, excess < -EXPAND_UNDER_US && margin < below)
                } else {
                    (excess, excess < -ms_us(self.config.expand_below_target_ms))
                };
                // A hold above what the jitter asks for is a delay to reach, packets buffered or
                // not.
                let lifting = self.hold_us > self.natural_target_us
                    && excess < -ms_us(self.config.expand_below_target_ms);
                if !lifting {
                    self.hold_refused_since_us = None;
                }
                if self.wants_accelerate(at, margin) {
                    if self.accelerate(at, &mut frames, &mut count, margin) {
                        return;
                    }
                } else if (lifting || (short && self.buffer.first_from(self.next_seq).is_none()))
                    && self.produced >= self.expand_from
                    && self.expand(at, first, lifting)
                {
                    return;
                }
            }
            // The last resort, for speech that has no clean period to take out.
            if excess > ms_us(self.config.drop_above_target_ms) {
                let since = *self.over_since_us.get_or_insert(at);
                if at - since > ms_us(self.config.drop_after_ms)
                    && at - self.last_drop_us >= ms_us(self.config.drop_interval_ms)
                    && self.drop_quietest(at, &mut frames, &mut count)
                {
                    return;
                }
            } else {
                self.over_since_us = None;
            }
            for frame in &frames[..count] {
                self.commit_decoded(frame, 0);
            }
            let last = frames[count - 1];
            self.output_len = last.offset + last.samples;
        }
    }

    fn stop_accelerating(&mut self) {
        self.accelerating = false;
        self.accelerate_since_us = None;
    }

    /// Whether to take periods out of the frame being played: once the delay has been far enough
    /// above the target for long enough, and until it is within a period of the target, at the
    /// pace the rate allows.
    fn wants_accelerate(&mut self, at: i64, excess: i64) -> bool {
        if !self.accelerating {
            if excess > ms_us(self.config.accelerate_above_target_ms) {
                let since = *self.accelerate_since_us.get_or_insert(at);
                self.accelerating = at - since >= ms_us(self.config.accelerate_after_ms);
            } else {
                self.accelerate_since_us = None;
            }
        }
        if self.accelerating && excess < samples_us(MIN_LAG) {
            self.stop_accelerating();
        }
        self.accelerating && self.produced >= self.accelerate_from
    }

    /// The share of the output accelerate may take out at this excess over the target.
    fn accelerate_rate(&self, excess: i64) -> f32 {
        let low = ms_us(self.config.accelerate_above_target_ms);
        let high = ms_us(self.config.accelerate_max_rate_above_ms).max(low + 1);
        let along = ((excess - low) as f32 / (high - low) as f32).clamp(0.0, 1.0);
        let (base, max) = (self.config.accelerate_rate, self.config.accelerate_max_rate);
        base + (max - base).max(0.0) * along
    }

    /// Decodes what follows `frames[..count]` without a gap until there are `want` frames or the
    /// lookahead is full.
    fn decode_ahead(&mut self, at: i64, frames: &mut [Decoded], count: &mut usize, want: usize) {
        while *count < want.min(frames.len()) {
            let previous = frames[*count - 1];
            if previous.offset + previous.samples >= LOOKAHEAD_SAMPLES {
                break;
            }
            match self.decode_contiguous(at, previous) {
                Some(next) => {
                    frames[*count] = next;
                    *count += 1;
                }
                None => break,
            }
        }
    }

    fn stretch_is_clean(&self, period: stretch::Period) -> bool {
        period.correlation >= self.config.stretch_min_correlation
            || period.energy < self.stretch_threshold
    }

    /// The best clean period at `seam` of at most `max_lag`, and of at most `room` (what the delay
    /// may move): when the best is longer than `room`, a shorter clean one (a single pitch period
    /// where two were best, say) if there is one.
    fn find_period(&self, seam: usize, shape: Shape, max_lag: usize, room: usize) -> Found {
        let Some(period) = self.analysis.period(seam, shape, max_lag) else {
            return Found::Unclean;
        };
        if !self.stretch_is_clean(period) {
            return Found::Unclean;
        }
        if period.lag <= room {
            return Found::Clean(period);
        }
        match self.analysis.period(seam, shape, room.min(max_lag)) {
            Some(shorter) if self.stretch_is_clean(shorter) => Found::Clean(shorter),
            _ => Found::TooLong,
        }
    }

    /// Takes pitch periods out of the frame being played and the ones decoded after it, as many
    /// as the rate allows (at least one), never past the target. False, with the frames decoded
    /// ahead left in `frames` as they were, when no clean period was found.
    fn accelerate(
        &mut self,
        at: i64,
        frames: &mut [Decoded; LOOKAHEAD_FRAMES],
        count: &mut usize,
        excess: i64,
    ) -> bool {
        let rate = self.accelerate_rate(excess);
        let want = if rate >= 0.5 { 3 } else { 2 };
        self.decode_ahead(at, frames, count, want);
        let input = frames[*count - 1].offset + frames[*count - 1].samples;
        let span = input.min(MAX_BLOCK);
        self.analysis.load(&[], &self.output[..span * CHANNELS]);
        let room = us_samples(excess).max(0) as usize;
        let mut within_a_period = false;
        // Removed / output at most `rate`, so removed at most rate / (1 + rate) of the input.
        let budget = (rate * input as f32 / (1.0 + rate)) as usize;
        let mut cuts = [(0usize, 0usize); MAX_CUTS];
        let (mut cut_count, mut searches) = (0, 0);
        let (mut read, mut write, mut removed) = (0, 0, 0);
        while cut_count < MAX_CUTS && searches < MAX_SEARCHES {
            let max_lag = ((span - read) / 2).min(MAX_LAG);
            if max_lag < MIN_LAG || (cut_count > 0 && removed + MIN_LAG > budget) {
                break;
            }
            searches += 1;
            let period = match self.find_period(read, Shape::After, max_lag, room - removed) {
                Found::Clean(period) => period,
                Found::TooLong => {
                    within_a_period = true;
                    break;
                }
                Found::Unclean => {
                    // Look again 5 ms on.
                    if write != read {
                        self.output.copy_within(
                            read * CHANNELS..(read + SEARCH_STEP) * CHANNELS,
                            write * CHANNELS,
                        );
                    }
                    read += SEARCH_STEP;
                    write += SEARCH_STEP;
                    continue;
                }
            };
            if cut_count > 0 && removed + period.lag > budget {
                break;
            }
            stretch::cut(&mut self.output, write, read, period.lag);
            cuts[cut_count] = (read, period.lag);
            cut_count += 1;
            write += period.lag;
            read += 2 * period.lag;
            removed += period.lag;
        }
        if within_a_period {
            // Done: the delay is within a period of the target.
            self.stop_accelerating();
        }
        if removed == 0 {
            if !within_a_period {
                self.counters.stretch_refused += 1;
            }
            return false;
        }
        self.output
            .copy_within(read * CHANNELS..input * CHANNELS, write * CHANNELS);
        // Where an input position ends up in the output: a cut's two periods become one.
        let cuts = &cuts[..cut_count];
        let map = |position: usize| {
            let mut out = position;
            for &(from, lag) in cuts {
                if position >= from + 2 * lag {
                    out -= lag;
                } else if position > from {
                    out -= (position - from) / 2;
                }
            }
            out
        };
        for frame in &frames[..*count] {
            let start = map(frame.offset);
            let end = map(frame.offset + frame.samples);
            let touched = cuts.iter().any(|&(from, lag)| {
                from < frame.offset + frame.samples && from + 2 * lag > frame.offset
            });
            let delay = self.delay_of(at + samples_us(start), frame.ts);
            self.delay_us = delay;
            let kind = if touched {
                FrameKind::Accelerated
            } else {
                FrameKind::Decoded
            };
            self.commit_at(start, end - start, kind, Some(frame.ts), Some(delay), 0);
            if let Some(segment) = self.last_segment() {
                segment.input = frame.samples;
            }
        }
        self.output_len = input - removed;
        self.counters.periods_removed += cut_count as u64;
        self.counters.accelerated += removed as u64;
        self.accelerate_from = self.produced + (removed as f32 / rate.max(0.01)) as u64;
        true
    }

    /// Plays one pitch period of the frame at the start of the output twice: the delay being
    /// under the target and nothing buffered after the frame, or `lifting`, the delay under a
    /// hold's floor. False when the audio has no clean period there, unless a hold has found none
    /// for `hold_unclean_after_ms`: then the best period there is, crossfaded as a clean one is.
    fn expand(&mut self, at: i64, first: Decoded, lifting: bool) -> bool {
        let block = first.samples.min(MAX_BLOCK);
        let max_lag = self.history_len.min(block).min(MAX_LAG);
        if max_lag < MIN_LAG || first.samples + max_lag > OUTPUT_CAPACITY {
            return false;
        }
        self.analysis.load(
            &self.history[..self.history_len * CHANNELS],
            &self.output[..block * CHANNELS],
        );
        // A period longer than the deficit is fine: a delay a little over the target costs
        // little, and the next underrun is further off.
        let period = match self.find_period(self.history_len, Shape::Around, max_lag, max_lag) {
            Found::Clean(period) => {
                self.hold_refused_since_us = None;
                period
            }
            Found::TooLong => return false,
            Found::Unclean => {
                self.counters.stretch_refused += 1;
                match self.unclean_period(at, lifting, max_lag) {
                    Some(period) => period,
                    None => return false,
                }
            }
        };
        let lag = period.lag;
        stretch::repeat(
            &mut self.output,
            first.samples,
            &self.history[..self.history_len * CHANNELS],
            lag,
        );
        self.commit_at(
            0,
            first.samples + lag,
            FrameKind::Expanded,
            Some(first.ts),
            Some(first.delay_us),
            0,
        );
        if let Some(segment) = self.last_segment() {
            segment.input = first.samples;
        }
        self.output_len = first.samples + lag;
        self.counters.periods_repeated += 1;
        self.counters.expanded += lag as u64;
        let rate = if lifting {
            self.config.hold_expand_rate
        } else {
            self.config.expand_rate
        };
        self.expand_from = self.produced + (lag as f32 / rate.max(0.01)) as u64;
        true
    }

    /// The best period at the seam whatever it correlates, while a hold has found no clean one
    /// for `hold_unclean_after_ms` (since `at` first found none): sound with few clean periods,
    /// much music, would reach its hold late, or never, otherwise.
    fn unclean_period(
        &mut self,
        at: i64,
        lifting: bool,
        max_lag: usize,
    ) -> Option<stretch::Period> {
        if !lifting {
            return None;
        }
        let since = *self.hold_refused_since_us.get_or_insert(at);
        if at - since < ms_us(self.config.hold_unclean_after_ms) {
            return None;
        }
        self.analysis
            .period(self.history_len, Shape::Around, max_lag)
    }

    /// The delay is far beyond the target: jumps over the buffered audio to the last packet that
    /// still plays at or after the target, crossfading from the frame that was due (decoded at
    /// the start of the output) into it. The packet before it is decoded first, unheard, so the
    /// decoder's state fits it. False when nothing buffered is late enough to jump to.
    fn catch_up(&mut self, at: i64, first: Decoded) -> bool {
        // What is jumped over came late because of a stall, the receiver's or the network's: once
        // the jump is sure, the window starts afresh, as after a restart, with the initial target
        // until it fills. The landing is chosen against that target already.
        let fresh = self.target_of(ms_us(self.config.initial_target_ms), self.arrival_clock(at));
        let mut land = None;
        for seq in self.next_seq..self.next_seq + crate::buffer::SLOTS as u64 {
            if let Some(slot) = self.buffer.get(seq) {
                if self.delay_of(at, slot.ts) < fresh {
                    break;
                }
                land = Some(slot);
            }
        }
        let Some(land) = land.filter(|land| land.seq > self.next_seq) else {
            // Nowhere to land: no jump, and the window keeps what it knows.
            return false;
        };
        let prime = first.samples;
        let landing = prime + MAX_PACKET_SAMPLES;
        if landing + land.samples as usize > OUTPUT_CAPACITY {
            return false;
        }
        self.jitter.restart_keeping_base();
        self.refresh_target(self.arrival_clock(at));
        if let Some(before) = self.buffer.get(land.seq - 1)
            && before.samples as usize <= MAX_PACKET_SAMPLES
        {
            let (output, buffer) = (&mut self.output, &self.buffer);
            let range = prime * CHANNELS..(prime + before.samples as usize) * CHANNELS;
            let _ = self
                .decoder
                .decode(buffer.payload(before.seq), &mut output[range]);
        }
        for seq in self.next_seq..land.seq {
            self.buffer.finish(seq, SlotState::Skipped);
        }
        let jumped = (land.ts - self.play_ts).max(0) as u64;
        self.next_seq = land.seq;
        self.play_ts = land.ts;
        let Some(next) = self.decode_next(at, landing) else {
            return false;
        };
        let fade = CATCH_UP_FADE.min(first.samples).min(next.samples);
        for i in 0..fade {
            let gain = ramp(i, fade);
            for c in 0..CHANNELS {
                let a = self.output[i * CHANNELS + c];
                let b = &mut self.output[(landing + i) * CHANNELS + c];
                *b = a * (1.0 - gain) + *b * gain;
            }
        }
        self.output
            .copy_within(landing * CHANNELS..(landing + next.samples) * CHANNELS, 0);
        self.push_event(FrameEvent {
            position: self.produced,
            samples: (first.samples as u64 + jumped) as u32,
            kind: FrameKind::Skipped,
            timestamp: Some(first.ts),
            delay_ms: None,
            spliced: 0,
        });
        let delay = self.delay_of(at, next.ts);
        self.delay_us = delay;
        self.commit_at(
            0,
            next.samples,
            FrameKind::Decoded,
            Some(next.ts),
            Some(delay),
            fade as u32,
        );
        self.output_len = next.samples;
        self.counters.catch_ups += 1;
        self.counters.caught_up += first.samples as u64 + jumped;
        self.over_since_us = None;
        self.stop_accelerating();
        true
    }

    /// Decodes the packet at the play position into the output buffer at `offset` and moves the
    /// play position past it. A packet that does not decode is concealed in its place, counted
    /// as lost, and never chosen to be dropped.
    fn decode_next(&mut self, at: i64, offset: usize) -> Option<Decoded> {
        let slot = self.buffer.get(self.next_seq)?;
        let ts = slot.ts;
        let play_at = at + samples_us(offset);
        let delay = self.delay_of(play_at, ts);
        let samples = slot.samples as usize;
        let range = offset * CHANNELS..(offset + samples) * CHANNELS;
        let (output, buffer) = (&mut self.output, &self.buffer);
        let decoded = self
            .decoder
            .decode(buffer.payload(self.next_seq), &mut output[range.clone()]);
        let dtx = is_dtx_packet(self.buffer.payload(self.next_seq));
        self.buffer.finish(self.next_seq, SlotState::Played);
        self.next_seq += 1;
        self.play_ts = ts + samples as i64;
        self.last_samples = samples;
        self.delay_us = delay;
        if decoded != Ok(samples) {
            self.note_loss(at);
            self.counters.concealed += samples as u64;
            self.last_was_dtx = false;
            self.conceal_with_fallback(offset, samples);
            self.conceal_run += samples;
            return Some(Decoded {
                offset,
                samples,
                ts,
                delay_us: delay,
                energy: f32::MAX,
            });
        }
        self.last_was_dtx = dtx;
        self.conceal_run = 0;
        if self.faded {
            fade_in(&mut self.output[range.clone()], FADE_IN);
            self.faded = false;
            self.reset_plc_fallback();
        } else {
            self.apply_merge(offset, samples, dtx);
        }
        Some(Decoded {
            offset,
            samples,
            ts,
            delay_us: delay,
            energy: mean_square(&self.output[range]),
        })
    }

    /// Decodes the packet after `previous` when it is here and follows it without a gap.
    fn decode_contiguous(&mut self, at: i64, previous: Decoded) -> Option<Decoded> {
        let slot = self.buffer.get(self.next_seq)?;
        let offset = previous.offset + previous.samples;
        if slot.ts != self.play_ts
            || offset + slot.samples as usize > OUTPUT_CAPACITY
            || is_dtx_packet(self.buffer.payload(self.next_seq))
        {
            return None;
        }
        self.decode_next(at, offset)
    }

    /// Decodes ahead what is buffered without a gap (it is already late enough) after the frames
    /// already decoded, and drops the quietest frame that has one after it. False when nothing
    /// follows the first frame yet.
    fn drop_quietest(
        &mut self,
        at: i64,
        frames: &mut [Decoded; LOOKAHEAD_FRAMES],
        count: &mut usize,
    ) -> bool {
        self.decode_ahead(at, frames, count, LOOKAHEAD_FRAMES);
        let count = *count;
        if count < 2 {
            return false;
        }
        let quietest = (0..count - 1)
            .min_by(|&a, &b| frames[a].energy.total_cmp(&frames[b].energy))
            .unwrap_or(0);
        self.counters.frames_dropped += 1;
        self.counters.dropped += frames[quietest].samples as u64;
        self.last_drop_us = at;
        self.splice_out(&frames[..count], quietest);
        true
    }

    /// Commits the decoded `frames` without frame `drop`, the frame after it crossfaded in over
    /// the dropped one's start (which follows the frame before without a seam).
    fn splice_out(&mut self, frames: &[Decoded], drop: usize) {
        let gone = frames[drop];
        let next = frames[drop + 1];
        let fade = SPLICE.min(gone.samples).min(next.samples);
        for i in 0..fade {
            let gain = ramp(i, fade);
            for c in 0..CHANNELS {
                let a = self.output[(gone.offset + i) * CHANNELS + c];
                let b = &mut self.output[(next.offset + i) * CHANNELS + c];
                *b = a * (1.0 - gain) + *b * gain;
            }
        }
        let end = frames[frames.len() - 1].offset + frames[frames.len() - 1].samples;
        self.output.copy_within(
            next.offset * CHANNELS..end * CHANNELS,
            gone.offset * CHANNELS,
        );
        for frame in &frames[..drop] {
            self.commit_decoded(frame, 0);
        }
        self.push_event(FrameEvent {
            position: self.produced + gone.offset as u64,
            samples: gone.samples as u32,
            kind: FrameKind::Dropped,
            timestamp: Some(gone.ts),
            delay_ms: Some(gone.delay_us as f32 / 1000.0),
            spliced: 0,
        });
        for (i, frame) in frames.iter().enumerate().skip(drop + 1) {
            let moved = Decoded {
                offset: frame.offset - gone.samples,
                ..*frame
            };
            self.commit_decoded(&moved, if i == drop + 1 { fade as u32 } else { 0 });
        }
        self.output_len = end - gone.samples;
    }

    fn commit_decoded(&mut self, frame: &Decoded, spliced: u32) {
        self.commit_at(
            frame.offset,
            frame.samples,
            FrameKind::Decoded,
            Some(frame.ts),
            Some(frame.delay_us),
            spliced,
        );
    }

    /// Records the output buffer's first `len` samples as made.
    fn commit(
        &mut self,
        len: usize,
        kind: FrameKind,
        ts: Option<i64>,
        delay: Option<i64>,
        spliced: u32,
    ) {
        self.commit_at(0, len, kind, ts, delay, spliced);
        self.output_len = len;
    }

    /// Records a frame's event. The output length is set by the caller once all are placed, and
    /// the made count moves when the buffer is handed out.
    fn commit_at(
        &mut self,
        offset: usize,
        len: usize,
        kind: FrameKind,
        ts: Option<i64>,
        delay: Option<i64>,
        spliced: u32,
    ) {
        self.push_event(FrameEvent {
            position: self.produced + offset as u64,
            samples: len as u32,
            kind,
            timestamp: ts,
            delay_ms: delay.map(|us| us as f32 / 1000.0),
            spliced,
        });
        if len > 0 && self.segment_count < SEGMENTS {
            self.segments[self.segment_count] = Segment {
                offset,
                len,
                input: len,
                ts,
            };
            self.segment_count += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_jump_with_nowhere_to_land_leaves_the_jitter_window_as_it_was() {
        let mut stream = PlayoutStream::new(PlayoutConfig::default()).unwrap();
        let t0 = Instant::now();
        // 20 ms CELT frames, 2 s of them, with some jitter: the window holds them all.
        let payload = [0xF8u8, 0xFF, 0xFE];
        for i in 0..100u64 {
            let packet = Packet {
                seq: 1_000 + i,
                timestamp: (i * 960) as u32,
                marker: false,
                payload: &payload,
            };
            let arrival = t0 + Duration::from_millis(20 * i + 20 + (i % 3) * 5);
            assert_eq!(stream.insert(packet, arrival), Insert::Buffered);
        }
        let (span, lateness) = (stream.jitter.span_us(), stream.jitter.lateness_us());
        assert!(span > 1_900_000 && lateness > 0);
        // Far over the target with only the packet at the play position buffered.
        stream.next_seq = 1_099;
        stream.timeline = true;
        let first = Decoded {
            samples: 960,
            ..Decoded::default()
        };
        let at = stream.time_us(t0) + 10_000_000;
        assert!(!stream.catch_up(at, first));
        assert_eq!(stream.jitter.span_us(), span);
        assert_eq!(stream.jitter.lateness_us(), lateness);
    }
}
