// The network's jitter from each packet's transit, its arrival time less its RTP time: the
// fastest packet of the window is the base, and a packet's lateness is how much slower than the
// base it was. The target delay covers a percentile of the lateness of the window's packets.

/// Packets kept: 10 s of 2.5 ms packets.
const CAPACITY: usize = 4096;

#[derive(Clone, Copy, Default)]
struct Entry {
    arrival_us: i64,
    transit_us: i64,
    /// For a packet the stream ran dry waiting for (or one of the burst that ended that wait,
    /// when those count with it): until when, on the arrival clock, its full lateness counts in
    /// the target.
    held_until_us: Option<i64>,
    /// Whether its transit counts in the percentile.
    in_percentile: bool,
}

/// The burst that ends a dry spell: the packets sent while the stream waited, which come all at
/// once right after the one it waited for.
#[derive(Clone, Copy)]
struct Burst {
    /// A packet sent (its RTP time on the arrival clock) before this belongs to it.
    sent_until_us: i64,
    held_until_us: i64,
}

pub(crate) struct JitterEstimator {
    entries: Box<[Entry]>,
    /// The oldest entry's index, and how many there are.
    head: usize,
    len: usize,
    /// The transit values, copied for the percentile's selection.
    scratch: Box<[i64]>,
    window_us: i64,
    /// How long a packet the stream ran dry for keeps its full lateness in the target when
    /// another such packet came within `lone_within_us` before it.
    underrun_hold_us: i64,
    /// How long it keeps it when none did.
    lone_underrun_hold_us: i64,
    lone_within_us: i64,
    /// Whether the burst that ends a dry spell counts with the packet waited for (held as long
    /// as it, and both left out of the percentile) rather than in the percentile.
    burst_with_underrun: bool,
    percentile: f64,
    newest_arrival_us: i64,
    /// The window's least transit.
    base_us: Option<i64>,
    /// The percentile's lateness above the base.
    lateness_us: i64,
    /// The greatest lateness of a packet the stream ran dry for, 0 without one.
    underrun_us: i64,
    /// When the newest packet the stream ran dry for came. Kept when the window starts afresh:
    /// it tells how often the path stalls, which a fresh window does not change.
    last_underrun_us: Option<i64>,
    burst: Option<Burst>,
}

impl JitterEstimator {
    /// A packet the stream ran dry for keeps its full lateness `underrun_hold_us`, whether or not
    /// another came before it.
    pub(crate) fn new(window_us: i64, underrun_hold_us: i64, percentile: f64) -> Self {
        JitterEstimator {
            entries: vec![Entry::default(); CAPACITY].into_boxed_slice(),
            head: 0,
            len: 0,
            scratch: vec![0; CAPACITY].into_boxed_slice(),
            window_us,
            underrun_hold_us,
            lone_underrun_hold_us: underrun_hold_us,
            lone_within_us: 0,
            burst_with_underrun: false,
            percentile,
            newest_arrival_us: i64::MIN,
            base_us: None,
            lateness_us: 0,
            underrun_us: 0,
            last_underrun_us: None,
            burst: None,
        }
    }

    /// A packet the stream ran dry for with no other such packet in the `within_us` before it
    /// keeps its full lateness only `hold_us`.
    pub(crate) fn with_lone_underrun_hold(mut self, hold_us: i64, within_us: i64) -> Self {
        self.lone_underrun_hold_us = hold_us;
        self.lone_within_us = within_us;
        self
    }

    /// Whether the packets of the burst that ends a dry spell count with the packet waited for.
    pub(crate) fn with_burst_counted_with_underrun(mut self, on: bool) -> Self {
        self.burst_with_underrun = on;
        self
    }

    pub(crate) fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.newest_arrival_us = i64::MIN;
        self.base_us = None;
        self.lateness_us = 0;
        self.underrun_us = 0;
        self.burst = None;
    }

    /// Starts the window afresh, keeping its base until packets come again: for a stream that
    /// jumped over what a stall of its own left in the buffer, whose lateness says nothing about
    /// the network.
    pub(crate) fn restart_keeping_base(&mut self) {
        let base = self.base_us;
        self.reset();
        self.base_us = base;
    }

    pub(crate) fn record(&mut self, arrival_us: i64, transit_us: i64, underrun: bool) {
        let entry = self.entry_for(arrival_us, transit_us, underrun);
        if self.len == CAPACITY {
            self.head = (self.head + 1) % CAPACITY;
            self.len -= 1;
        }
        let index = (self.head + self.len) % CAPACITY;
        self.entries[index] = entry;
        self.len += 1;
        self.newest_arrival_us = self.newest_arrival_us.max(arrival_us);
        while self.len > 1
            && self.entries[self.head].arrival_us < self.newest_arrival_us - self.window_us
        {
            self.head = (self.head + 1) % CAPACITY;
            self.len -= 1;
        }
        self.update();
    }

    /// A packet's entry, and what it starts or ends of a burst.
    fn entry_for(&mut self, arrival_us: i64, transit_us: i64, underrun: bool) -> Entry {
        let sent_us = arrival_us - transit_us;
        let lateness = transit_us - self.base_us.map_or(transit_us, |base| base.min(transit_us));
        if underrun {
            let repeated = self
                .last_underrun_us
                .is_some_and(|last| arrival_us - last <= self.lone_within_us);
            let hold_us = if repeated {
                self.underrun_hold_us
            } else {
                self.lone_underrun_hold_us
            };
            self.last_underrun_us = Some(
                self.last_underrun_us
                    .map_or(arrival_us, |last| last.max(arrival_us)),
            );
            let held_until_us = arrival_us + hold_us;
            // What was sent while the stream waited comes right after this packet: it was sent
            // within this packet's lateness after it.
            self.burst = self.burst_with_underrun.then_some(Burst {
                sent_until_us: sent_us + lateness,
                held_until_us,
            });
            return Entry {
                arrival_us,
                transit_us,
                held_until_us: Some(held_until_us),
                in_percentile: !self.burst_with_underrun,
            };
        }
        if let Some(burst) = self.burst {
            // The burst ends at the first packet that was not sent while the stream waited, or
            // that is no later than the percentile covers anyway.
            if sent_us < burst.sent_until_us && lateness > self.lateness_us {
                return Entry {
                    arrival_us,
                    transit_us,
                    held_until_us: Some(burst.held_until_us),
                    in_percentile: false,
                };
            }
            self.burst = None;
        }
        Entry {
            arrival_us,
            transit_us,
            held_until_us: None,
            in_percentile: true,
        }
    }

    fn update(&mut self) {
        let mut base = i64::MAX;
        let mut underrun = i64::MIN;
        let mut counted = 0;
        for i in 0..self.len {
            let entry = self.entries[(self.head + i) % CAPACITY];
            base = base.min(entry.transit_us);
            if entry
                .held_until_us
                .is_some_and(|until| self.newest_arrival_us <= until)
            {
                underrun = underrun.max(entry.transit_us);
            }
            if entry.in_percentile {
                self.scratch[counted] = entry.transit_us;
                counted += 1;
            }
        }
        self.base_us = Some(base);
        self.lateness_us = if counted == 0 {
            0
        } else {
            let rank = ((counted as f64 * self.percentile).ceil() as usize).clamp(1, counted) - 1;
            let (_, at, _) = self.scratch[..counted].select_nth_unstable(rank);
            *at - base
        };
        self.underrun_us = if underrun == i64::MIN {
            0
        } else {
            underrun - base
        };
    }

    pub(crate) fn base_us(&self) -> Option<i64> {
        self.base_us
    }

    pub(crate) fn lateness_us(&self) -> i64 {
        self.lateness_us
    }

    pub(crate) fn underrun_lateness_us(&self) -> i64 {
        self.underrun_us
    }

    /// The time between the oldest and newest arrival in the window.
    pub(crate) fn span_us(&self) -> i64 {
        if self.len == 0 {
            0
        } else {
            self.newest_arrival_us - self.entries[self.head].arrival_us
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lateness_is_the_percentile_above_the_fastest_packet() {
        let mut estimator = JitterEstimator::new(10_000_000, 10_000_000, 0.97);
        // 100 packets: transit 30 ms, every tenth 10 ms slower, and three 100 ms slower.
        for i in 0..100i64 {
            let extra = match i {
                10 | 50 | 90 => 100_000,
                _ if i % 10 == 5 => 10_000,
                _ => 0,
            };
            estimator.record(i * 20_000, 30_000 + extra, false);
        }
        assert_eq!(estimator.base_us(), Some(30_000));
        // The 97th of 100 sorted values is still a 10 ms one; the 98th is the first 100 ms one.
        assert_eq!(estimator.lateness_us(), 10_000);
    }

    #[test]
    fn packets_older_than_the_window_leave_it() {
        let mut estimator = JitterEstimator::new(1_000_000, 1_000_000, 0.97);
        estimator.record(0, 10_000, true);
        estimator.record(500_000, 50_000, false);
        assert_eq!(estimator.base_us(), Some(10_000));
        assert_eq!(estimator.underrun_lateness_us(), 0);
        estimator.record(1_200_000, 60_000, false);
        assert_eq!(estimator.base_us(), Some(50_000));
        assert_eq!(estimator.span_us(), 700_000);
    }

    #[test]
    fn a_packet_the_stream_ran_dry_for_counts_with_its_full_lateness() {
        let mut estimator = JitterEstimator::new(10_000_000, 10_000_000, 0.97);
        for i in 0..200i64 {
            estimator.record(i * 20_000, 30_000, i == 100);
        }
        estimator.record(4_000_000, 230_000, true);
        assert_eq!(estimator.underrun_lateness_us(), 200_000);
        assert_eq!(estimator.lateness_us(), 0);
    }

    /// 20 ms packets, transit 30 ms, from `from` (packet number) to `to`, recorded on time.
    fn on_time(estimator: &mut JitterEstimator, from: i64, to: i64) {
        for i in from..to {
            estimator.record(i * 20_000 + 30_000, 30_000, false);
        }
    }

    /// A sender stall of `stall` ms at packet `at`: the packets due in it all arrive at its end,
    /// the first of them the one the stream ran dry for.
    fn stall(estimator: &mut JitterEstimator, at: i64, stall: i64) {
        let end = at * 20_000 + stall * 1_000 + 30_000;
        for (k, i) in (at..at + stall / 20).enumerate() {
            estimator.record(end, end - i * 20_000, k == 0);
        }
    }

    #[test]
    fn a_lone_dry_spell_keeps_its_raise_the_short_hold_and_one_within_the_window_after_another_the_long_one()
     {
        let mut estimator = JitterEstimator::new(10_000_000, 10_000_000, 0.97)
            .with_lone_underrun_hold(2_000_000, 20_000_000);
        on_time(&mut estimator, 0, 400);
        stall(&mut estimator, 400, 300);
        assert_eq!(estimator.underrun_lateness_us(), 300_000);
        // 1.9 s after it the raise is still there; 2.1 s after it, gone.
        on_time(&mut estimator, 415, 510);
        assert_eq!(estimator.underrun_lateness_us(), 300_000);
        on_time(&mut estimator, 510, 520);
        assert_eq!(estimator.underrun_lateness_us(), 0);
        // A second stall 8 s after the first keeps its raise 10 s.
        stall(&mut estimator, 800, 300);
        on_time(&mut estimator, 815, 1_300);
        assert_eq!(estimator.underrun_lateness_us(), 300_000);
        on_time(&mut estimator, 1_300, 1_320);
        assert_eq!(estimator.underrun_lateness_us(), 0);
        // One more 25 s after that is lone again.
        on_time(&mut estimator, 1_320, 2_050);
        stall(&mut estimator, 2_050, 300);
        on_time(&mut estimator, 2_065, 2_160);
        assert_eq!(estimator.underrun_lateness_us(), 300_000);
        on_time(&mut estimator, 2_160, 2_170);
        assert_eq!(estimator.underrun_lateness_us(), 0);
    }

    #[test]
    fn the_burst_that_ends_a_dry_spell_counts_with_it_and_not_in_the_percentile() {
        // 500 ms of packets due in a stall are 25 of the window's 500: in the percentile they
        // would keep the 97th 200 ms late for the whole window.
        let mut counted = JitterEstimator::new(10_000_000, 10_000_000, 0.97)
            .with_lone_underrun_hold(2_000_000, 20_000_000)
            .with_burst_counted_with_underrun(true);
        let mut plain = JitterEstimator::new(10_000_000, 10_000_000, 0.97)
            .with_lone_underrun_hold(2_000_000, 20_000_000);
        for estimator in [&mut counted, &mut plain] {
            on_time(estimator, 0, 400);
            stall(estimator, 400, 500);
            on_time(estimator, 425, 450);
            assert_eq!(estimator.underrun_lateness_us(), 500_000);
            on_time(estimator, 450, 530);
        }
        assert_eq!(counted.underrun_lateness_us(), 0);
        assert_eq!(counted.lateness_us(), 0);
        assert_eq!(plain.underrun_lateness_us(), 0);
        assert!(plain.lateness_us() >= 180_000, "{}", plain.lateness_us());
    }

    #[test]
    fn a_late_packet_after_the_burst_counts_in_the_percentile_again() {
        let mut estimator = JitterEstimator::new(10_000_000, 10_000_000, 0.5)
            .with_burst_counted_with_underrun(true);
        on_time(&mut estimator, 0, 10);
        stall(&mut estimator, 10, 100);
        // On time, then late packets no longer sent while the stream waited: the median moves
        // to them once they are half the window's counted packets.
        on_time(&mut estimator, 15, 16);
        for i in 16..30 {
            estimator.record(i * 20_000 + 130_000, 130_000, false);
        }
        assert_eq!(estimator.lateness_us(), 100_000);
    }
}
