// The network's jitter from each packet's transit, its arrival time less its RTP time: the
// fastest packet of the window is the base, and a packet's lateness is how much slower than the
// base it was. The target delay covers a percentile of the lateness of the window's packets.

/// Packets kept: 10 s of 2.5 ms packets.
const CAPACITY: usize = 4096;

#[derive(Clone, Copy, Default)]
struct Entry {
    arrival_us: i64,
    transit_us: i64,
    /// It came after the stream had run dry waiting for it.
    underrun: bool,
}

pub(crate) struct JitterEstimator {
    entries: Box<[Entry]>,
    /// The oldest entry's index, and how many there are.
    head: usize,
    len: usize,
    /// The transit values, copied for the percentile's selection.
    scratch: Box<[i64]>,
    window_us: i64,
    /// How long a packet the stream ran dry for keeps its full lateness in the target.
    underrun_hold_us: i64,
    percentile: f64,
    newest_arrival_us: i64,
    /// The window's least transit.
    base_us: Option<i64>,
    /// The percentile's lateness above the base.
    lateness_us: i64,
    /// The greatest lateness of a packet the stream ran dry for, 0 without one.
    underrun_us: i64,
}

impl JitterEstimator {
    pub(crate) fn new(window_us: i64, underrun_hold_us: i64, percentile: f64) -> Self {
        JitterEstimator {
            entries: vec![Entry::default(); CAPACITY].into_boxed_slice(),
            head: 0,
            len: 0,
            scratch: vec![0; CAPACITY].into_boxed_slice(),
            window_us,
            underrun_hold_us,
            percentile,
            newest_arrival_us: i64::MIN,
            base_us: None,
            lateness_us: 0,
            underrun_us: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.newest_arrival_us = i64::MIN;
        self.base_us = None;
        self.lateness_us = 0;
        self.underrun_us = 0;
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
        if self.len == CAPACITY {
            self.head = (self.head + 1) % CAPACITY;
            self.len -= 1;
        }
        let index = (self.head + self.len) % CAPACITY;
        self.entries[index] = Entry {
            arrival_us,
            transit_us,
            underrun,
        };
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

    fn update(&mut self) {
        let mut base = i64::MAX;
        let mut underrun = i64::MIN;
        for i in 0..self.len {
            let entry = self.entries[(self.head + i) % CAPACITY];
            base = base.min(entry.transit_us);
            if entry.underrun && entry.arrival_us >= self.newest_arrival_us - self.underrun_hold_us
            {
                underrun = underrun.max(entry.transit_us);
            }
            self.scratch[i] = entry.transit_us;
        }
        let rank = ((self.len as f64 * self.percentile).ceil() as usize).clamp(1, self.len) - 1;
        let (_, at, _) = self.scratch[..self.len].select_nth_unstable(rank);
        self.base_us = Some(base);
        self.lateness_us = *at - base;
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
}
