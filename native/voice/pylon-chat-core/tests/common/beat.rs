//! Whether some work holds up the thread it runs on.

use std::{pin::pin, time::Duration};

use tokio::time::{Instant, interval, sleep};

const BEAT: Duration = Duration::from_millis(10);

/// How much later than with nothing beside it the beat may come.
const MARGIN: Duration = Duration::from_millis(5);

/// Later than this with nothing beside it, and the machine is too busy to tell anything. A system
/// whose timers tick every 15.6 ms wakes a task up to that late, and a little more by rounding.
const TOO_BUSY: Duration = Duration::from_millis(25);

/// What has to hold the thread up for `assert_nothing_held_up` to fail for certain: a beat is due
/// within the first 10 ms of it and comes at least 40 ms late, against 30 ms at most allowed.
#[allow(
    dead_code,
    reason = "only one of the programs this is part of names it"
)]
pub const CERTAINLY_SEEN: Duration = Duration::from_millis(50);

/// The latest that a task which wants to run every 10 ms ran while `work` did, on the same thread.
async fn lateness(work: impl Future<Output = ()>) -> Duration {
    let mut work = pin!(work);
    let mut beat = interval(BEAT);
    let begun = Instant::now();
    let mut latest = Duration::ZERO;
    loop {
        tokio::select! {
            biased;
            due = beat.tick() => latest = latest.max(Instant::now() - due),
            () = &mut work => break,
        }
    }
    let took = begun.elapsed();
    assert!(took > BEAT * 10, "over after {took:?}, too soon to tell");
    // One that came due while the last of the work held the thread is still to be seen.
    let due = beat.tick().await;
    latest.max(Instant::now() - due)
}

/// Runs `work` beside a 10 ms beat and fails when the beat comes more than 5 ms later than it does
/// with nothing beside it, which is measured right before. A stall of the machine can spoil a try,
/// so one good try of ten is enough; work that holds the thread up spoils every one.
pub async fn assert_nothing_held_up(mut work: impl AsyncFnMut()) {
    let mut tries = Vec::new();
    for _ in 0..10 {
        let alone = lateness(sleep(Duration::from_millis(400))).await;
        let beside = lateness(work()).await;
        if alone <= TOO_BUSY && beside <= alone + MARGIN {
            println!("the beat was {alone:?} late alone and {beside:?} beside the work");
            return;
        }
        tries.push((alone, beside));
    }
    panic!("the beat's lateness alone and beside the work, in every try: {tries:?}");
}
