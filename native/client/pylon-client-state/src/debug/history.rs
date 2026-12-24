//! The last two minutes of each stream's figures.

use std::collections::VecDeque;

use pylon_call_api::{Figure, StreamOf, StreamStats};

/// One sample a second: two minutes.
pub const SAMPLES: usize = 120;
/// A stream is forgotten once it was not told of this many times in a row: one missed report must
/// not wipe what was seen of it.
pub const MISSED: u32 = 10;
/// Concealed sound is counted in samples of 48 kHz.
const SAMPLES_PER_MS: f64 = 48.0;

/// What was measured in one second.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub at_ms: u64,
    pub stats: StreamStats,
    /// The samples of sound that were made up since the sample before.
    pub concealed: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct History {
    pub of: StreamOf,
    pub newest: StreamStats,
    pub samples: VecDeque<Sample>,
    missed: u32,
}

impl History {
    fn new(stats: &StreamStats) -> Self {
        Self {
            of: stats.of.clone(),
            newest: stats.clone(),
            samples: VecDeque::with_capacity(SAMPLES),
            missed: 0,
        }
    }

    fn add(&mut self, stats: &StreamStats, at_ms: u64) {
        let concealed = |stats: &StreamStats| stats.figures.get(&Figure::ConcealedMs).copied();
        let before = self.samples.back().and_then(|last| concealed(&last.stats));
        let grown = grown(before, concealed(stats));
        if self.samples.len() == SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            at_ms,
            stats: stats.clone(),
            concealed: grown.map(|ms| (ms * SAMPLES_PER_MS).round()),
        });
        self.newest = stats.clone();
        self.missed = 0;
    }

    pub fn figure(&self, figure: Figure) -> Option<f64> {
        self.newest.figures.get(&figure).copied()
    }

    /// The sound made up in the last second.
    pub fn concealed(&self) -> Option<f64> {
        self.samples.back()?.concealed
    }
}

/// How much a counter grew. `None` when either end is missing, or when it went backwards: it was
/// started again, and a negative growth would read as a healthy zero.
pub fn grown(before: Option<f64>, now: Option<f64>) -> Option<f64> {
    let (before, now) = (before?, now?);
    (now >= before).then_some(now - before)
}

/// Adds a second's figures to what there is, in the order the streams first came.
pub fn take(streams: &mut Vec<History>, told: &[StreamStats], at_ms: u64) {
    for stream in streams.iter_mut() {
        stream.missed += 1;
    }
    for stats in told {
        let at = streams.iter().position(|stream| stream.of == stats.of);
        let at = at.unwrap_or_else(|| {
            streams.push(History::new(stats));
            streams.len() - 1
        });
        streams[at].add(stats, at_ms);
    }
    streams.retain(|stream| stream.missed < MISSED);
}
