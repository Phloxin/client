//! How often progress is told.

use std::time::Duration;

use tokio::time::Instant;

/// Nine of these fit in a second, which leaves the end, told whenever it comes, to be the tenth.
const APART: Duration = Duration::from_millis(112);

/// Lets through the steps of one transfer that are to be told: at most 10 in any second, each
/// further than the one before, and the end always.
#[derive(Default)]
pub(crate) struct Pace {
    told: Option<(Instant, u64)>,
}

impl Pace {
    /// Whether to tell that `done` bytes are through. `end`: that is all of them.
    pub fn tell(&mut self, done: u64, end: bool) -> bool {
        let now = Instant::now();
        let tell = match self.told {
            None => true,
            Some((at, before)) => done > before && (end || now - at >= APART),
        };
        if tell {
            self.told = Some((now, done));
        }
        tell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn no_second_holds_more_than_10_steps_and_the_end_is_among_them() {
        let begun = Instant::now();
        let mut pace = Pace::default();
        let mut told = Vec::new();
        const TOTAL: u64 = 1234;
        for done in 1..=TOTAL {
            if pace.tell(done, done == TOTAL) {
                told.push((begun.elapsed(), done));
            }
            // The same again, as after a request that is sent a second time.
            assert!(!pace.tell(done, done == TOTAL));
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
        assert_eq!(told.last().unwrap().1, TOTAL);
        assert!(told.is_sorted_by(|a, b| a.1 < b.1));
        assert!(told.len() > 25, "{told:?}");
        for (from, _) in &told {
            let second = *from..*from + Duration::from_secs(1);
            let within = told.iter().filter(|(at, _)| second.contains(at)).count();
            assert!(within <= 10, "{within} from {from:?}");
        }
    }
}
