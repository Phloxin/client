// The one way out of the program, whoever asks for it: the call is left and waited for, then the
// video layer is shut down, and only then may the window go. The layer's thread draws through
// the window's display, and a program that ends before the call has left stays in the channel for
// everyone else.

use std::time::{Duration, Instant};

/// Exit code returned by a worker when a downloaded update is ready to be applied by the
/// supervisor.
pub const APPLY_UPDATE_EXIT_CODE: i32 = 76;

/// Classification of a worker process exit code by the crash supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind {
    Clean,
    Usage,
    RestartNormal,
    ApplyUpdate,
    Crash,
}

/// Classifies a worker exit code so intentional exits (clean quit, usage refusal, normal restart,
/// and update handoff) are never treated as crashes.
pub fn classify_exit_code(code: Option<i32>) -> ExitKind {
    match code {
        Some(0) => ExitKind::Clean,
        Some(2) => ExitKind::Usage,
        Some(c) if c == i32::from(crate::supervisor::RESTART_NORMAL_EXIT_CODE) => {
            ExitKind::RestartNormal
        }
        Some(APPLY_UPDATE_EXIT_CODE) => ExitKind::ApplyUpdate,
        _ => ExitKind::Crash,
    }
}

/// How long the call may take to leave. Its own waits, one after the other, come to about 9 s.
const LEAVE_LIMIT: Duration = Duration::from_secs(10);

/// How often `finish` looks whether the call has ended.
const LOOK_EVERY: Duration = Duration::from_millis(10);

/// What asks for the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    WindowClosed,
    EscapeKey,
    LeaveButton,
    TimeUp,
    SupervisorGone,
    /// The toolkit is ending already: the display went away, or the session of the user ends.
    AppQuits,
}

/// What the way out ends.
pub trait Ends {
    /// Says that the call is over for good, so that no supervisor brings it back.
    fn say_ended(&mut self);
    /// Asks the call to leave.
    fn send_leave(&mut self);
    /// Whether the call's thread, or anything else that uses the video layer, still runs.
    fn running(&self) -> bool;
    fn shut_layer_down(&mut self);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Staying,
    Leaving {
        since: Instant,
    },
    Left,
}

/// How far the way out has come. Only the first to ask starts it.
#[derive(Debug, Default)]
pub struct Exit(State);

impl Exit {
    /// Someone asks for the end at `now`. True when the window may go at once.
    #[must_use]
    pub fn ask(&mut self, asked: Asked, now: Instant, ends: &mut impl Ends) -> bool {
        if self.0 != State::Staying {
            return false;
        }
        tracing::info!(?asked, "leaving");
        self.0 = State::Leaving { since: now };
        ends.say_ended();
        ends.send_leave();
        self.look(now, ends)
    }

    /// Looks at `now` whether everything has ended or the limit has passed. True once: the
    /// window may go.
    #[must_use]
    pub fn look(&mut self, now: Instant, ends: &mut impl Ends) -> bool {
        let State::Leaving { since } = self.0 else {
            return false;
        };
        let running = ends.running();
        if running && now.saturating_duration_since(since) < LEAVE_LIMIT {
            return false;
        }
        if running {
            tracing::warn!("the call has not left within {LEAVE_LIMIT:?}: ending without it");
        }
        self.0 = State::Left;
        ends.shut_layer_down();
        true
    }

    /// Goes all the way before it returns, for a caller after whom the window is gone.
    pub fn finish(&mut self, asked: Asked, ends: &mut impl Ends) {
        let mut left = self.ask(asked, Instant::now(), ends) || !self.leaving();
        while !left {
            std::thread::sleep(LOOK_EVERY);
            left = self.look(Instant::now(), ends);
        }
    }

    /// Asked for and not through yet.
    pub fn leaving(&self) -> bool {
        matches!(self.0, State::Leaving { .. })
    }

    /// Whether anyone has asked.
    pub fn asked(&self) -> bool {
        self.0 != State::Staying
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex, mpsc},
        thread::JoinHandle,
    };

    use super::*;

    type Record = Arc<Mutex<Vec<&'static str>>>;

    /// A call on a thread of its own that ends some time after it is told to leave, and a layer
    /// and a phase that only note what is done to them.
    struct Recording {
        record: Record,
        leave: mpsc::Sender<()>,
        call: JoinHandle<()>,
    }

    impl Recording {
        fn new(leaving_takes: Duration) -> Self {
            let record = Record::default();
            let (leave, asked) = mpsc::channel();
            let of_the_call = Arc::clone(&record);
            let call = std::thread::spawn(move || {
                if asked.recv().is_ok() {
                    std::thread::sleep(leaving_takes);
                    of_the_call.lock().unwrap().push("call returned");
                }
            });
            Self {
                record,
                leave,
                call,
            }
        }

        fn note(&self, what: &'static str) {
            self.record.lock().unwrap().push(what);
        }

        fn noted(&self) -> Vec<&'static str> {
            self.record.lock().unwrap().clone()
        }
    }

    impl Ends for Recording {
        fn say_ended(&mut self) {
            self.note("phase ended");
        }
        fn send_leave(&mut self) {
            self.note("leave");
            let _ = self.leave.send(());
        }
        fn running(&self) -> bool {
            !self.call.is_finished()
        }
        fn shut_layer_down(&mut self) {
            self.note("layer shut down");
        }
    }

    const WAYS: [Asked; 5] = [
        Asked::WindowClosed,
        Asked::EscapeKey,
        Asked::LeaveButton,
        Asked::TimeUp,
        Asked::SupervisorGone,
    ];

    const IN_ORDER: [&str; 5] = [
        "phase ended",
        "leave",
        "call returned",
        "layer shut down",
        "window released",
    ];

    #[test]
    fn each_way_out_leaves_once_and_lets_the_window_go_after_the_call_returned_and_the_layer_went()
    {
        for asked in WAYS {
            let mut ends = Recording::new(Duration::from_millis(100));
            let mut exit = Exit::default();
            let from = Instant::now();
            let mut go = exit.ask(asked, from, &mut ends);
            // Asked again, by hand and by anything else, while it waits.
            for again in WAYS {
                assert!(!exit.ask(again, from, &mut ends), "{asked:?}");
            }
            while !go {
                assert!(from.elapsed() < Duration::from_secs(5), "{asked:?}");
                std::thread::sleep(Duration::from_millis(1));
                go = exit.look(from, &mut ends);
            }
            ends.note("window released");
            assert!(!exit.look(from, &mut ends), "let go of twice");
            assert_eq!(ends.noted(), IN_ORDER, "{asked:?}");
        }
    }

    #[test]
    fn a_call_that_does_not_return_is_given_up_at_the_limit_and_the_layer_still_goes_first() {
        for asked in WAYS {
            let mut ends = Recording::new(Duration::from_secs(3_600));
            let mut exit = Exit::default();
            let from = Instant::now();
            assert!(!exit.ask(asked, from, &mut ends), "{asked:?}");
            let short = from + LEAVE_LIMIT - Duration::from_millis(1);
            assert!(!exit.look(short, &mut ends), "{asked:?}");
            assert_eq!(ends.noted(), ["phase ended", "leave"], "{asked:?}");
            assert!(exit.look(from + LEAVE_LIMIT, &mut ends), "{asked:?}");
            let noted = ["phase ended", "leave", "layer shut down"];
            assert_eq!(ends.noted(), noted, "{asked:?}");
        }
    }

    #[test]
    fn where_the_window_goes_without_asking_the_call_has_left_and_the_layer_is_down_when_that_returns()
     {
        let mut ends = Recording::new(Duration::from_millis(100));
        let mut exit = Exit::default();
        exit.finish(Asked::AppQuits, &mut ends);
        ends.note("window released");
        assert_eq!(ends.noted(), IN_ORDER);
        // The way out has been taken: there is nothing left to end.
        exit.finish(Asked::AppQuits, &mut ends);
        assert_eq!(ends.noted(), IN_ORDER);
    }

    #[test]
    fn where_the_window_goes_during_a_leave_that_leave_is_waited_for() {
        let mut ends = Recording::new(Duration::from_millis(100));
        let mut exit = Exit::default();
        assert!(!exit.ask(Asked::EscapeKey, Instant::now(), &mut ends));
        exit.finish(Asked::AppQuits, &mut ends);
        ends.note("window released");
        assert_eq!(ends.noted(), IN_ORDER);
    }
}
