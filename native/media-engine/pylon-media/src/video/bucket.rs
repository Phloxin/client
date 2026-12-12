// The capture producers' rate limit and pacing, on any system: the newest frame waits for the
// pipeline, which takes no more than `fps` of them a second.

use std::time::{Duration, Instant};

/// Tokens of the rate limit: up to this many frames may go at once after a quiet spell.
const TOKENS: f64 = 1.5;
/// The longest a capture producer waits without looking at the stop flag.
const WAIT_STEP: Duration = Duration::from_millis(20);

/// What a capture producer does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pace {
    /// The waiting frame goes to the pipeline now; its token is spent.
    Take,
    /// Nothing new by the time asked for.
    Idle,
    /// Wait this long for a newer frame or the token, then look again.
    Wait(Duration),
}

/// A token bucket that fills at `fps`.
#[derive(Debug)]
pub(crate) struct TokenBucket {
    fps: f64,
    tokens: f64,
    refilled: Option<Instant>,
}

impl TokenBucket {
    pub(crate) fn new(fps: u32) -> TokenBucket {
        TokenBucket {
            fps: fps as f64,
            tokens: TOKENS,
            refilled: None,
        }
    }

    fn refill(&mut self, now: Instant) {
        if let Some(at) = self.refilled {
            self.tokens = (self.tokens + now.saturating_duration_since(at).as_secs_f64() * self.fps).min(TOKENS);
        }
        self.refilled = Some(now);
    }

    /// The next step at `now` of a producer with a frame waiting or not (`pending`), whose
    /// pipeline asked for one by `until`.
    pub(crate) fn pace(&mut self, now: Instant, pending: bool, until: Instant) -> Pace {
        self.refill(now);
        if pending && self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Pace::Take;
        }
        let wake = if pending {
            // A frame waits for its token. Newer ones may replace it meanwhile.
            now + Duration::from_secs_f64((1.0 - self.tokens) / self.fps)
        } else {
            if now >= until {
                return Pace::Idle;
            }
            until
        };
        Pace::Wait(wake.saturating_duration_since(now).min(WAIT_STEP).max(Duration::from_micros(100)))
    }
}
