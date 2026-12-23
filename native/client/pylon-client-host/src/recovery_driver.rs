// Brings a lost video layer back without holding up the thread that notices the loss.
//
// `RecoveryPlan` decides: when a lost or refused layer is opened again, when it is opened in
// software, and when video stays off. `RecoveryDriver` carries that out on a thread of its own:
// close the old layer, wait, open the new one, the close and the open each under a deadline. A
// driver call that does not end in time is left behind on its thread and counted, never waited
// for. The outcome comes back through a callback, for the owner to hand to `finished`.

use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "windows")]
use pylon_video_layer::WINDOWS_RECOVERY_SETTLE;
use pylon_video_layer::{
    GPU_OPEN_DEADLINE, RecoveryAction, RecoveryController, RecoveryState,
    recovery::LAYER_CLOSE_DEADLINE,
};

/// The wait before the software layer is opened, once hardware attempts are used up.
const DEGRADED_DELAY: Duration = Duration::from_millis(100);

/// One attempt at opening the layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reopen {
    /// `None` for the software layer that follows the last attempt.
    pub attempt: Option<u32>,
    pub delay: Duration,
    pub reason: String,
}

impl Reopen {
    pub fn software(&self) -> bool {
        self.attempt.is_none()
    }

    /// What the window says while this attempt is under way.
    pub fn banner(&self) -> String {
        match self.attempt {
            Some(attempt) => format!(
                "Recovering video device (attempt {attempt}): {}",
                self.reason
            ),
            None => format!("Video degraded to software mode: {}", self.reason),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Situation {
    /// There is a layer.
    Open,
    /// An attempt is under way or scheduled.
    Reopening,
    /// No layer, and none is coming until a new loss is reported.
    Off,
}

/// What to do about a layer that was lost or did not open.
#[derive(Debug)]
struct RecoveryPlan {
    controller: RecoveryController,
    situation: Situation,
}

impl RecoveryPlan {
    fn new() -> Self {
        Self {
            controller: RecoveryController::new(),
            situation: Situation::Open,
        }
    }

    /// The layer is lost: the attempt to make. `None` while one is under way already, or when
    /// video stays off.
    fn on_lost(&mut self, now: Instant, reason: &str) -> Option<Reopen> {
        if self.situation == Situation::Reopening {
            return None;
        }
        self.next(now, reason)
    }

    /// The attempt under way did not open a layer: the next one, or `None` when video stays off.
    fn on_open_failed(&mut self, now: Instant, reason: &str) -> Option<Reopen> {
        self.next(now, reason)
    }

    /// The attempt under way opened a layer.
    fn on_opened(&mut self) {
        self.situation = Situation::Open;
        if !self.degraded() {
            self.controller.on_recovered();
        }
    }

    /// No layer is opened any more, whatever comes of the attempt under way.
    fn give_up(&mut self) {
        self.situation = Situation::Off;
    }

    fn state(&self) -> &RecoveryState {
        self.controller.state()
    }

    fn reopening(&self) -> bool {
        self.situation == Situation::Reopening
    }

    fn degraded(&self) -> bool {
        matches!(self.state(), RecoveryState::Degraded { .. })
    }

    fn next(&mut self, now: Instant, reason: &str) -> Option<Reopen> {
        let was_degraded = self.degraded();
        let (attempt, delay) = match self.controller.on_trigger(now, reason) {
            RecoveryAction::Retry { attempt, delay } => (Some(attempt), delay),
            // The software layer was the last resort, and it is what failed.
            RecoveryAction::Degrade { reason } if was_degraded => {
                self.controller.on_degraded(reason);
                self.situation = Situation::Off;
                return None;
            }
            RecoveryAction::Degrade { .. } => (None, DEGRADED_DELAY),
        };
        self.situation = Situation::Reopening;
        Some(Reopen {
            attempt,
            delay,
            reason: reason.to_string(),
        })
    }
}

/// How an attempt ended, for the driver's owner to give to `RecoveryDriver::finished`.
pub struct Attempted<L>(Result<L, String>);

/// What the owner does once an attempt ended.
pub enum Recovered<L> {
    /// Use this layer. `software` when it is the degraded one.
    Layer { layer: L, software: bool },
    /// It failed and the next attempt is under way.
    Retrying(Reopen),
    /// Video stays off, for this reason.
    Off(String),
}

type Open<L> = Arc<dyn Fn(bool) -> Result<L, String> + Send + Sync>;
type Done<L> = Arc<dyn Fn(Attempted<L>) + Send + Sync>;

pub struct RecoveryDriver<L> {
    plan: RecoveryPlan,
    software: bool,
    open: Open<L>,
    done: Done<L>,
    gate: Arc<Gate>,
    left_behind: Arc<AtomicUsize>,
}

impl<L: Send + 'static> RecoveryDriver<L> {
    /// `open` opens a layer, in software when given `true`; `done` takes each attempt's outcome.
    /// Both run on the driver's own threads.
    pub fn new(
        open: impl Fn(bool) -> Result<L, String> + Send + Sync + 'static,
        done: impl Fn(Attempted<L>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            plan: RecoveryPlan::new(),
            software: false,
            open: Arc::new(open),
            done: Arc::new(done),
            gate: Arc::default(),
            left_behind: Arc::default(),
        }
    }

    /// The layer is lost: `close` ends what is left of it and an attempt follows, both on another
    /// thread. Returns at once with the attempt, or `None` when none is made: one is under way
    /// already, or video stays off (`state` says so).
    pub fn trigger(
        &mut self,
        now: Instant,
        reason: &str,
        close: impl FnOnce() + Send + 'static,
    ) -> Option<Reopen> {
        let reopen = self.plan.on_lost(now, reason);
        match &reopen {
            Some(reopen) => self.start(reopen, Some(Box::new(close))),
            None => self.leave_to_close(Box::new(close)),
        }
        reopen
    }

    /// An attempt ended at `now`.
    pub fn finished(&mut self, now: Instant, attempted: Attempted<L>) -> Recovered<L> {
        let error = match attempted.0 {
            Ok(layer) => {
                self.plan.on_opened();
                return Recovered::Layer {
                    layer,
                    software: self.software,
                };
            }
            Err(error) => error,
        };
        if self.gate.closed() {
            self.plan.give_up();
            return Recovered::Off(error);
        }
        match self.plan.on_open_failed(now, &error) {
            Some(reopen) => {
                self.start(&reopen, None);
                Recovered::Retrying(reopen)
            }
            None => Recovered::Off(error),
        }
    }

    /// Whether an attempt is under way or scheduled.
    pub fn busy(&self) -> bool {
        self.plan.reopening()
    }

    pub fn state(&self) -> &RecoveryState {
        self.plan.state()
    }

    /// Driver calls that did not end within their deadline and were left on their threads.
    pub fn left_behind(&self) -> usize {
        self.left_behind.load(Ordering::Acquire)
    }

    fn start(&mut self, reopen: &Reopen, close: Option<Box<dyn FnOnce() + Send>>) {
        self.software = reopen.software();
        let software = self.software;
        #[cfg(target_os = "windows")]
        let settle = reopen.delay.max(WINDOWS_RECOVERY_SETTLE);
        #[cfg(not(target_os = "windows"))]
        let settle = reopen.delay;
        let open = Arc::clone(&self.open);
        let done = Arc::clone(&self.done);
        let gate = Arc::clone(&self.gate);
        let left_behind = Arc::clone(&self.left_behind);
        let attempt = gate.busy();
        let started = std::thread::Builder::new()
            .name("pylon-layer-recovery".into())
            .spawn(move || {
                let _attempt = attempt;
                if let Some(close) = close
                    && within(LAYER_CLOSE_DEADLINE, &left_behind, close).is_err()
                {
                    tracing::warn!("the old video layer did not close in time: left behind");
                }
                let Some(opening) = gate.enter_after(settle) else {
                    done(Attempted(Err("no layer is opened any more".into())));
                    return;
                };
                let layer = within(GPU_OPEN_DEADLINE, &left_behind, move || {
                    let _opening = opening;
                    open(software)
                });
                done(Attempted(layer.and_then(|opened| opened)));
            });
        if let Err(err) = started {
            (self.done)(Attempted(Err(format!("no thread to open it on: {err}"))));
        }
    }

    fn leave_to_close(&self, close: Box<dyn FnOnce() + Send>) {
        let closing = self.gate.busy();
        let _ = std::thread::Builder::new()
            .name("pylon-layer-close".into())
            .spawn(move || {
                let _closing = closing;
                close();
            });
    }
}

impl<L> RecoveryDriver<L> {
    /// Opens nothing more. An attempt under way still ends with an outcome, soon.
    pub fn close(&self) {
        self.gate.close();
    }

    /// Whether a layer is still being closed or opened, or was opened and not handed to
    /// `finished` yet: each of them uses the window. A driver call that was left behind does not
    /// count.
    pub fn unfinished(&self) -> bool {
        self.plan.reopening() || self.gate.in_use()
    }

    /// Opens nothing more, and waits up to `within` for a close and an open that are running:
    /// they use the window, which the caller is about to let go.
    pub fn stop(&self, within: Duration) {
        self.gate.close_and_wait(within);
    }
}

impl<L> Drop for RecoveryDriver<L> {
    fn drop(&mut self) {
        self.stop(GPU_OPEN_DEADLINE);
    }
}

/// `work`'s result, from a thread of its own, or an error once `deadline` passed. A result that
/// comes later is dropped on that thread.
fn within<T: Send + 'static>(
    deadline: Duration,
    left_behind: &AtomicUsize,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("pylon-layer-call".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|err| format!("no thread for it: {err}"))?;
    rx.recv_timeout(deadline).map_err(|err| match err {
        mpsc::RecvTimeoutError::Timeout => {
            left_behind.fetch_add(1, Ordering::AcqRel);
            format!("no answer within {} ms", deadline.as_millis())
        }
        mpsc::RecvTimeoutError::Disconnected => "it panicked".into(),
    })
}

/// Lets opens through until it is closed, and knows how much still uses the window.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    closed: bool,
    waited: bool,
    /// Attempts and closes under way, each with an end in time.
    busy: usize,
    /// Opens that have not returned, those left behind too.
    opening: usize,
}

struct Busy(Arc<Gate>);

struct Opening(Arc<Gate>);

impl Gate {
    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn busy(self: &Arc<Self>) -> Busy {
        self.state().busy += 1;
        Busy(Arc::clone(self))
    }

    /// Waits `settle` and lets an open through, or returns at once when the gate closes.
    fn enter_after(self: &Arc<Self>, settle: Duration) -> Option<Opening> {
        let (mut state, _) = self
            .changed
            .wait_timeout_while(self.state(), settle, |state| !state.closed)
            .unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        state.opening += 1;
        Some(Opening(Arc::clone(self)))
    }

    fn closed(&self) -> bool {
        self.state().closed
    }

    fn in_use(&self) -> bool {
        self.state().busy > 0
    }

    fn close(&self) {
        self.state().closed = true;
        self.changed.notify_all();
    }

    /// Waits only the first time: what did not end by then is not waited for again.
    fn close_and_wait(&self, within: Duration) {
        self.close();
        let mut state = self.state();
        if std::mem::replace(&mut state.waited, true) {
            return;
        }
        let _ = self
            .changed
            .wait_timeout_while(state, within, |state| state.busy > 0 || state.opening > 0);
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.state().busy -= 1;
        self.0.changed.notify_all();
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.0.state().opening -= 1;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_failed_open_is_tried_again_and_the_third_failure_degrades() {
        let mut plan = RecoveryPlan::new();
        let t0 = Instant::now();
        let first = plan.on_lost(t0, "device removed").unwrap();
        assert_eq!((first.attempt, first.delay), (Some(1), 250 * MS));
        let second = plan.on_open_failed(t0 + 300 * MS, "busy").unwrap();
        assert_eq!((second.attempt, second.delay), (Some(2), 1_000 * MS));
        let third = plan.on_open_failed(t0 + 1_400 * MS, "busy").unwrap();
        assert_eq!((third.attempt, third.delay), (Some(3), 3_000 * MS));
        assert!(!third.software());

        let software = plan.on_open_failed(t0 + 4_500 * MS, "busy").unwrap();
        assert!(software.software());
        assert!(software.banner().contains("degraded to software mode"));
        assert!(matches!(plan.state(), RecoveryState::Degraded { .. }));
    }

    #[test]
    fn a_software_layer_that_opens_stays_degraded_and_one_that_fails_leaves_video_off() {
        let t0 = Instant::now();
        let degraded = || {
            let mut plan = RecoveryPlan::new();
            plan.on_lost(t0, "lost").unwrap();
            for _ in 0..3 {
                plan.on_open_failed(t0, "busy").unwrap();
            }
            plan
        };
        let mut opened = degraded();
        opened.on_opened();
        assert!(matches!(opened.state(), RecoveryState::Degraded { .. }));

        let mut failed = degraded();
        assert_eq!(failed.on_open_failed(t0, "no device"), None);
        assert_eq!(
            failed.state(),
            &RecoveryState::Degraded {
                reason: "no device".into()
            }
        );
    }

    #[test]
    fn a_loss_reported_while_an_attempt_is_under_way_starts_no_second_one() {
        let mut plan = RecoveryPlan::new();
        let t0 = Instant::now();
        assert!(plan.on_lost(t0, "lost").is_some());
        assert_eq!(plan.on_lost(t0, "lost again"), None);
    }

    #[test]
    fn after_one_failed_open_no_tick_finds_neither_a_layer_nor_an_attempt_scheduled() {
        let mut plan = RecoveryPlan::new();
        let start = Instant::now();
        let mut opens = 0;
        let mut layer = false;
        let mut due = plan
            .on_lost(start, "device removed")
            .map(|reopen| start + reopen.delay);
        for tick in 0..6_000u32 {
            let now = start + 100 * MS * tick;
            if due.is_some_and(|at| now >= at) {
                opens += 1;
                due = if opens == 1 {
                    plan.on_open_failed(now, "still resetting")
                        .map(|reopen| now + reopen.delay)
                } else {
                    layer = true;
                    plan.on_opened();
                    None
                };
            }
            assert!(
                layer || due.is_some(),
                "tick {tick}: no layer and nothing scheduled after {opens} opens"
            );
        }
        assert!(layer);
        assert_eq!(opens, 2);
        assert_eq!(plan.state(), &RecoveryState::Healthy);
    }

    /// Runs `driver` as an interface thread does until an attempt ends, beating every 10 ms:
    /// the outcome and the longest time between two beats.
    fn beat_until_attempted(
        outcomes: &mpsc::Receiver<Attempted<u32>>,
        from: Instant,
    ) -> (Attempted<u32>, Duration) {
        let (mut last, mut longest) = (from, Duration::ZERO);
        loop {
            let got = outcomes.recv_timeout(10 * MS);
            longest = longest.max(last.elapsed());
            last = Instant::now();
            if let Ok(attempted) = got {
                return (attempted, longest);
            }
            assert!(from.elapsed() < 20_000 * MS, "no attempt ended");
        }
    }

    #[test]
    fn the_trigger_returns_within_50_ms_and_the_caller_goes_on_while_the_open_takes_1_s() {
        let (tx, outcomes) = mpsc::channel();
        let mut driver = RecoveryDriver::new(
            |_| {
                std::thread::sleep(1_000 * MS);
                Ok(7u32)
            },
            move |attempted| tx.send(attempted).unwrap(),
        );
        let from = Instant::now();
        let reopen = driver.trigger(from, "device removed", || std::thread::sleep(300 * MS));
        let took = from.elapsed();
        assert_eq!(reopen.unwrap().attempt, Some(1));
        assert!(took < 50 * MS, "the trigger took {took:?}");

        let (attempted, longest) = beat_until_attempted(&outcomes, from);
        assert!(longest < 500 * MS, "the caller was held for {longest:?}");
        assert!(from.elapsed() >= 1_550 * MS, "close, settle and open");
        let Recovered::Layer { layer, software } = driver.finished(Instant::now(), attempted)
        else {
            panic!("no layer");
        };
        assert_eq!((layer, software), (7, false));
        assert_eq!(driver.left_behind(), 0);
    }

    #[test]
    fn a_close_and_an_open_that_never_end_are_left_behind_and_the_next_attempt_is_made() {
        let (tx, outcomes) = mpsc::channel();
        let hangs = AtomicBool::new(true);
        let mut driver = RecoveryDriver::new(
            move |_| {
                if hangs.swap(false, Ordering::AcqRel) {
                    std::thread::sleep(60_000 * MS);
                }
                Ok(8u32)
            },
            move |attempted| tx.send(attempted).unwrap(),
        );
        let from = Instant::now();
        driver
            .trigger(from, "stuck", || std::thread::sleep(60_000 * MS))
            .unwrap();
        let (attempted, _) = beat_until_attempted(&outcomes, from);
        assert!(from.elapsed() < LAYER_CLOSE_DEADLINE + GPU_OPEN_DEADLINE + 2_000 * MS);
        let Recovered::Retrying(again) = driver.finished(Instant::now(), attempted) else {
            panic!("not tried again");
        };
        assert_eq!(again.attempt, Some(2));
        assert_eq!(driver.left_behind(), 2);
        let (attempted, _) = beat_until_attempted(&outcomes, Instant::now());
        assert!(matches!(
            driver.finished(Instant::now(), attempted),
            Recovered::Layer { layer: 8, .. }
        ));
        // The hung open still holds the window: a stop waits for it no longer than told.
        let from = Instant::now();
        driver.stop(20 * MS);
        assert!(from.elapsed() < 500 * MS);
    }

    #[test]
    fn a_stopped_driver_opens_nothing_more() {
        let opened = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&opened);
        let mut driver = RecoveryDriver::new(
            move |_| {
                seen.store(true, Ordering::Release);
                Ok(1u32)
            },
            |_| {},
        );
        driver.trigger(Instant::now(), "lost", || {}).unwrap();
        driver.stop(Duration::ZERO);
        std::thread::sleep(900 * MS);
        assert!(!opened.load(Ordering::Acquire));
    }

    /// Takes the driver's outcomes in until nothing of it uses the window: how long that took.
    fn let_it_finish(
        driver: &mut RecoveryDriver<u32>,
        outcomes: &mpsc::Receiver<Attempted<u32>>,
    ) -> Duration {
        let from = Instant::now();
        while driver.unfinished() {
            assert!(from.elapsed() < 5_000 * MS, "still unfinished");
            if let Ok(attempted) = outcomes.recv_timeout(5 * MS) {
                driver.finished(Instant::now(), attempted);
            }
        }
        from.elapsed()
    }

    #[test]
    fn a_driver_closed_during_the_wait_before_an_open_is_finished_once_the_old_layer_closed() {
        let (tx, outcomes) = mpsc::channel();
        let mut driver = RecoveryDriver::new(
            |_| -> Result<u32, String> { panic!("opened after it was closed") },
            move |attempted| tx.send(attempted).unwrap(),
        );
        let closed = Arc::new(AtomicBool::new(false));
        let closes = Arc::clone(&closed);
        assert!(!driver.unfinished());
        driver
            .trigger(Instant::now(), "lost", move || {
                std::thread::sleep(100 * MS);
                closes.store(true, Ordering::Release);
            })
            .unwrap();
        driver.close();
        assert!(driver.unfinished(), "the old layer still uses the window");
        let took = let_it_finish(&mut driver, &outcomes);
        assert!(closed.load(Ordering::Acquire));
        // Well before the wait and a second attempt would have been through.
        assert!(took < 240 * MS, "{took:?}");
    }

    #[test]
    fn a_layer_that_opens_after_the_driver_was_closed_is_unfinished_until_it_is_taken() {
        let (tx, outcomes) = mpsc::channel();
        let (opens, opening) = mpsc::channel();
        let mut driver = RecoveryDriver::new(
            move |_| {
                opens.send(()).unwrap();
                std::thread::sleep(100 * MS);
                Ok(9u32)
            },
            move |attempted| tx.send(attempted).unwrap(),
        );
        driver.trigger(Instant::now(), "lost", || {}).unwrap();
        opening.recv_timeout(5_000 * MS).unwrap();
        driver.close();
        let attempted = outcomes.recv_timeout(5_000 * MS).unwrap();
        driver.stop(1_000 * MS);
        assert!(driver.unfinished(), "nobody has the layer yet");
        assert!(matches!(
            driver.finished(Instant::now(), attempted),
            Recovered::Layer { layer: 9, .. }
        ));
        assert!(!driver.unfinished());
    }
}
