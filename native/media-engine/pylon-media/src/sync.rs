// What each stream of the mixer plays, for the video presenter, and the hold a stream's sound is
// asked for so that it waits for its picture. The output device's real-time callback writes the
// played times and reads the holds; the presenter reads the played times and writes the holds.
//
// A fixed table of slots, one per place of the mixer's stream table, made off the audio thread:
// after `new` nothing here allocates, locks, logs or calls the system, and nothing loops without a
// bound, so the audio thread can write it and no thread ever waits for another.
//
// A slot's played time is a sequence lock over atomics, with one writer, the audio thread: it makes
// the sequence odd, writes the fields, and makes the sequence even again. A reader reads the
// sequence, the fields, and the sequence again, and keeps what it read only when the two were equal
// and even; it tries four times at most and then gives up rather than wait for the writer. The
// fences order the fields against the sequence: a reader that saw any field of a write that began
// after its first look at the sequence sees the sequence changed on its second look.
//
// The hold is apart from the lock, one atomic any thread writes: the delay in microseconds with the
// slot's generation beside it, the count of times the slot has changed hands. The audio thread
// takes a hold only when its generation is the slot's own, so a hold written for a stream that has
// left its slot never reaches the stream that comes after it. Its writer needs the slot's sink and
// state alone, which are written in that order: with the state read first, the sink read after it is
// the state's own or a newer one, whose generation is newer too. So it needs no whole read of the
// slot, and no write of the audio thread under way makes it lose a hold.

use std::{
    hint::spin_loop,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering, fence},
    },
    time::{Duration, Instant},
};

/// What a stream plays: the RTP timestamp (as on the wire, 48 kHz) of the sample that reaches the
/// device at `plays_at` (the pull's play time, the output's latency included), and the stream's
/// current jitter-buffer delay at that pull (without the output's latency).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Played {
    pub rtp_time: u32,
    pub plays_at: Instant,
    pub delay: Duration,
}

/// How often a reader looks at a slot before it gives up.
const TRIES: usize = 4;
/// `state`: the slot has a stream, and that stream's played time is set.
const TAKEN: u64 = 1;
const PLAYING: u64 = 2;
/// The generation's place in `state` and in `hold`.
const GENERATION_SHIFT: u32 = 32;
const LOW: u64 = 0xFFFF_FFFF;

/// One place of the table. Aligned to a cache line so that readers of one slot do not pull in
/// the line the audio thread is writing for another.
#[repr(align(64))]
#[derive(Default)]
struct Slot {
    /// Odd while the audio thread writes the five fields below.
    seq: AtomicU64,
    sink: AtomicU64,
    /// The generation in the high half, `TAKEN` and `PLAYING` in the low.
    state: AtomicU64,
    rtp_time: AtomicU32,
    /// Nanoseconds from the table's base, as the bits of an `i64`.
    plays_at: AtomicU64,
    /// The stream's current delay in nanoseconds, saturated at `u64::MAX`.
    delay_ns: AtomicU64,
    /// The generation it was written for in the high half, microseconds in the low. Any thread.
    hold: AtomicU64,
}

/// One consistent read of a slot's locked fields.
#[derive(Clone, Copy)]
struct Seen {
    sink: u64,
    state: u64,
    rtp_time: u32,
    plays_at: i64,
    delay_ns: u64,
}

impl Seen {
    fn holds(&self, sink: u64) -> bool {
        self.state & TAKEN != 0 && self.sink == sink
    }
}

impl Slot {
    /// The locked fields, or `None` when no consistent read was had in `TRIES` looks.
    fn read(&self) -> Option<Seen> {
        for _ in 0..TRIES {
            let before = self.seq.load(Ordering::Acquire);
            if before & 1 == 0 {
                let seen = Seen {
                    sink: self.sink.load(Ordering::Relaxed),
                    state: self.state.load(Ordering::Relaxed),
                    rtp_time: self.rtp_time.load(Ordering::Relaxed),
                    plays_at: self.plays_at.load(Ordering::Relaxed) as i64,
                    delay_ns: self.delay_ns.load(Ordering::Relaxed),
                };
                fence(Ordering::Acquire);
                if self.seq.load(Ordering::Relaxed) == before {
                    return Some(seen);
                }
            }
            spin_loop();
        }
        None
    }

    /// The state of the slot while it is `sink`'s, whether or not the audio thread is writing it.
    fn taken_by(&self, sink: u64) -> Option<u64> {
        let state = self.state.load(Ordering::Acquire);
        (state & TAKEN != 0 && self.sink.load(Ordering::Relaxed) == sink).then_some(state)
    }

    /// Writes the locked fields. The audio thread's alone.
    fn write(&self, seen: Seen) {
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.sink.store(seen.sink, Ordering::Relaxed);
        // After the sink, for `taken_by`.
        self.state.store(seen.state, Ordering::Release);
        self.rtp_time.store(seen.rtp_time, Ordering::Relaxed);
        self.plays_at.store(seen.plays_at as u64, Ordering::Relaxed);
        self.delay_ns.store(seen.delay_ns, Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }
}

fn generation(packed: u64) -> u64 {
    packed >> GENERATION_SHIFT
}

/// Every mixer stream's played time, and the hold a stream's sound is asked for. A fixed table of
/// slots made off the audio thread; the audio thread writes and reads it with atomics only (no
/// lock, no allocation, no system call); any other thread reads and writes it wait-free. Clone
/// shares the table.
#[derive(Clone)]
pub struct PlayedClocks {
    slots: Arc<[Slot]>,
    base: Instant,
}

impl std::fmt::Debug for PlayedClocks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayedClocks").field("slots", &self.slots.len()).finish()
    }
}

impl PlayedClocks {
    /// A table of `slots` (the mixer's `MAX_STREAMS`).
    pub fn new(slots: usize) -> PlayedClocks {
        PlayedClocks { slots: (0..slots).map(|_| Slot::default()).collect(), base: Instant::now() }
    }

    /// The table's size.
    pub fn slots(&self) -> usize {
        self.slots.len()
    }

    fn offset(&self, at: Instant) -> Option<i64> {
        match at.checked_duration_since(self.base) {
            Some(after) => i64::try_from(after.as_nanos()).ok(),
            None => i64::try_from(self.base.duration_since(at).as_nanos()).ok().map(|before| -before),
        }
    }

    fn instant(&self, offset: i64) -> Option<Instant> {
        if offset >= 0 {
            self.base.checked_add(Duration::from_nanos(offset as u64))
        } else {
            self.base.checked_sub(Duration::from_nanos(offset.unsigned_abs()))
        }
    }

    /// The slot holding `sink`, read consistently.
    fn find(&self, sink: u64) -> Option<Seen> {
        self.slots.iter().find_map(|slot| slot.read().filter(|seen| seen.holds(sink)))
    }

    // ---- Any thread -------------------------------------------------------------------------

    /// The stream's last played time; `None` without a slot for the sink, while the stream plays
    /// nothing on the sender's timeline (silence, concealment past its fade), or when no
    /// consistent read was had in four tries. A played time is as old as its `plays_at` says: an
    /// output that does not run publishes nothing.
    pub fn get(&self, sink: u64) -> Option<Played> {
        let seen = self.find(sink)?;
        if seen.state & PLAYING == 0 {
            return None;
        }
        Some(Played { rtp_time: seen.rtp_time, plays_at: self.instant(seen.plays_at)?, delay: Duration::from_nanos(seen.delay_ns) })
    }

    /// The least delay the stream's jitter buffer must have, to hold a stream's sound to its
    /// picture. `Duration::ZERO` lets it go. Taken by the audio thread at its next pull; ignored
    /// for a microphone. Lost only when the sink has no slot (written again by the caller).
    pub fn hold(&self, sink: u64, delay: Duration) {
        let Some((slot, state)) = self.slots.iter().find_map(|slot| Some((slot, slot.taken_by(sink)?))) else {
            return;
        };
        let micros = u64::try_from(delay.as_micros()).unwrap_or(u64::MAX).min(LOW);
        let packed = (generation(state) << GENERATION_SHIFT) | micros;
        slot.hold.store(packed, Ordering::Release);
    }

    // ---- The audio thread, by the slot of its fixed stream table ------------------------------

    /// The stream `sink` in `slot` plays `played` (`None`: nothing on the sender's timeline). A
    /// sink new to the slot starts a new generation there, which no hold written before is for.
    pub fn publish(&self, slot: usize, sink: u64, played: Option<Played>) {
        let Some(entry) = self.slots.get(slot) else {
            return;
        };
        // The audio thread is the only writer of these: it reads back what it wrote.
        let state = entry.state.load(Ordering::Relaxed);
        let mut generation = generation(state);
        if state & TAKEN == 0 || entry.sink.load(Ordering::Relaxed) != sink {
            generation = (generation + 1) & LOW;
        }
        let at = played.and_then(|played| {
            let delay_ns = u64::try_from(played.delay.as_nanos()).unwrap_or(u64::MAX);
            Some((played.rtp_time, self.offset(played.plays_at)?, delay_ns))
        });
        let (flags, rtp_time, plays_at, delay_ns) = match at {
            Some((rtp_time, plays_at, delay_ns)) => (TAKEN | PLAYING, rtp_time, plays_at, delay_ns),
            None => (TAKEN, 0, 0, 0),
        };
        entry.write(Seen { sink, state: (generation << GENERATION_SHIFT) | flags, rtp_time, plays_at, delay_ns });
    }

    /// The hold asked for the stream in `slot`, `Duration::ZERO` without one.
    pub fn held(&self, slot: usize) -> Duration {
        let Some(entry) = self.slots.get(slot) else {
            return Duration::ZERO;
        };
        let state = entry.state.load(Ordering::Relaxed);
        let hold = entry.hold.load(Ordering::Acquire);
        if state & TAKEN == 0 || generation(hold) != generation(state) {
            return Duration::ZERO;
        }
        Duration::from_micros(hold & LOW)
    }

    /// The slot's stream is gone: no sink, no played time, and a new generation, so a hold
    /// written for the stream that left is never taken.
    pub fn clear(&self, slot: usize) {
        let Some(entry) = self.slots.get(slot) else {
            return;
        };
        let state = entry.state.load(Ordering::Relaxed);
        if state & TAKEN == 0 {
            return;
        }
        let generation = (generation(state) + 1) & LOW;
        entry.write(Seen { sink: 0, state: generation << GENERATION_SHIFT, rtp_time: 0, plays_at: 0, delay_ns: 0 });
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::atomic::AtomicBool, thread};

    use super::*;

    #[test]
    fn a_played_time_comes_back_exactly_for_its_sink_and_none_comes_for_another_or_without_one() {
        let clocks = PlayedClocks::new(4);
        let at = Instant::now() + Duration::from_nanos(123_456_789);
        let delay = Duration::from_nanos(42_500_123);
        assert_eq!(clocks.get(7), None);
        clocks.publish(2, 7, Some(Played { rtp_time: u32::MAX - 3, plays_at: at, delay }));
        assert_eq!(clocks.get(7), Some(Played { rtp_time: u32::MAX - 3, plays_at: at, delay }));
        assert_eq!(clocks.get(8), None);
        // An instant before the table was made comes back as exactly.
        let early = clocks.base - Duration::from_millis(5);
        clocks.publish(1, 8, Some(Played { rtp_time: 9, plays_at: early, delay: Duration::from_millis(60) }));
        assert_eq!(clocks.get(8), Some(Played { rtp_time: 9, plays_at: early, delay: Duration::from_millis(60) }));
        // Nothing on the sender's timeline: the slot is the sink's, with no played time.
        clocks.publish(2, 7, None);
        assert_eq!(clocks.get(7), None);
        clocks.clear(1);
        assert_eq!(clocks.get(8), None);
        // A slot out of the table is ignored.
        clocks.publish(9, 10, Some(Played { rtp_time: 1, plays_at: at, delay: Duration::ZERO }));
        assert_eq!(clocks.held(9), Duration::ZERO);
        assert_eq!(clocks.get(10), None);
    }

    #[test]
    fn a_hold_reaches_the_stream_it_was_written_for_and_never_the_one_after_it_in_its_slot() {
        let clocks = PlayedClocks::new(2);
        let at = Instant::now();
        let played = Played { rtp_time: 0, plays_at: at, delay: Duration::from_millis(40) };
        // Without a slot for the sink the hold is lost.
        clocks.hold(7, Duration::from_millis(80));
        clocks.publish(0, 7, Some(played));
        assert_eq!(clocks.held(0), Duration::ZERO);
        clocks.hold(7, Duration::from_millis(80));
        assert_eq!(clocks.held(0), Duration::from_millis(80));
        // It stays while the same stream goes on publishing, and goes with `ZERO`.
        clocks.publish(0, 7, None);
        assert_eq!(clocks.held(0), Duration::from_millis(80));
        clocks.hold(7, Duration::ZERO);
        assert_eq!(clocks.held(0), Duration::ZERO);
        clocks.hold(7, Duration::from_millis(60));
        // The stream leaves and another takes the slot, the same sink id included (a new
        // session's): the hold written before is not theirs.
        clocks.clear(0);
        assert_eq!(clocks.held(0), Duration::ZERO);
        clocks.publish(0, 7, Some(played));
        assert_eq!(clocks.held(0), Duration::ZERO);
        // A sink that replaces another in its slot without a clear starts a generation too.
        clocks.hold(7, Duration::from_millis(60));
        clocks.publish(0, 8, Some(played));
        assert_eq!(clocks.held(0), Duration::ZERO);
        // A hold written for a stream that left after it was looked up is not taken either: the
        // stale write is made by hand, as a writer that lost the race would make it.
        let stale = ((generation(clocks.slots[0].state.load(Ordering::Relaxed)) - 1) << GENERATION_SHIFT) | 40_000;
        clocks.slots[0].hold.store(stale, Ordering::Release);
        assert_eq!(clocks.held(0), Duration::ZERO);
    }

    #[test]
    fn while_the_writer_is_in_the_middle_of_a_write_a_reader_gives_up_after_four_tries_and_a_hold_still_reaches_its_stream() {
        let clocks = PlayedClocks::new(1);
        let at = Instant::now();
        let played = Played { rtp_time: 5, plays_at: at, delay: Duration::from_millis(45) };
        clocks.publish(0, 7, Some(played));
        clocks.hold(7, Duration::from_millis(30));
        // The writer stopped between making the sequence odd and even again (its thread was
        // preempted): readers neither wait nor take what they see.
        let seq = clocks.slots[0].seq.load(Ordering::Relaxed);
        clocks.slots[0].seq.store(seq + 1, Ordering::Relaxed);
        assert_eq!(clocks.get(7), None);
        // A hold written meanwhile is taken, its release above all: a presenter that ends releases
        // once and never again. One for a sink without a slot goes nowhere.
        clocks.hold(7, Duration::from_millis(90));
        assert_eq!(clocks.held(0), Duration::from_millis(90));
        clocks.hold(8, Duration::from_millis(20));
        assert_eq!(clocks.held(0), Duration::from_millis(90));
        clocks.hold(7, Duration::ZERO);
        assert_eq!(clocks.held(0), Duration::ZERO);
        // The write ends: readers see the slot again.
        clocks.slots[0].seq.store(seq + 2, Ordering::Release);
        assert_eq!(clocks.get(7), Some(played));
    }

    #[test]
    fn readers_on_other_threads_never_get_a_torn_played_time_while_the_writer_runs() {
        // The writer alternates the slot between two sinks, each with played times whose fields
        // are tied: sink 7's instant is `t0` plus its timestamp in microseconds and its delay is
        // the timestamp in microseconds; sink 9's instant and delay both add one second. A read
        // that mixed two writes would break the tie, or give one sink's times to the other.
        let clocks = PlayedClocks::new(3);
        let t0 = Instant::now();
        let stop = Arc::new(AtomicBool::new(false));
        let kept = Arc::new(AtomicU64::new(0));
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let (clocks, stop, kept) = (clocks.clone(), stop.clone(), kept.clone());
                thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        for (sink, offset) in [(7, 0), (9, 1_000_000)] {
                            if let Some(played) = clocks.get(sink) {
                                let expected = Duration::from_micros(u64::from(played.rtp_time) + offset);
                                let whole = played.plays_at == t0 + expected && played.delay == expected;
                                assert!(whole, "torn read for sink {sink}: {played:?}");
                                kept.fetch_add(1, Ordering::Relaxed);
                            }
                            // Holds written all along must never disturb the played times.
                            clocks.hold(sink, Duration::from_micros(sink));
                        }
                    }
                })
            })
            .collect();
        // At least 200 000 writes, and on until the readers have kept 20 000 reads between them
        // (a loaded machine may run them late), within a bound.
        let mut k = 0u32;
        while k < 200_000 || (kept.load(Ordering::Relaxed) < 20_000 && k < 200_000_000) {
            let (sink, offset) = if k.is_multiple_of(2) { (7, 0) } else { (9, 1_000_000) };
            let delta = Duration::from_micros(u64::from(k) + offset);
            let played = Played { rtp_time: k, plays_at: t0 + delta, delay: delta };
            clocks.publish(1, sink, Some(played));
            let _ = clocks.held(1);
            k += 1;
        }
        stop.store(true, Ordering::Relaxed);
        for reader in readers {
            reader.join().unwrap();
        }
        // The readers did read, and every value they kept was whole.
        let kept = kept.load(Ordering::Relaxed);
        assert!(kept >= 20_000, "{kept} reads kept over {k} writes");
    }
}
