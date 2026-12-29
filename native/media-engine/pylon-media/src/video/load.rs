// How long encoding takes, and what gives way when it takes too long: the picture's size or the
// frame rate. For encoders on the CPU, where a frame that takes longer than the time to the next
// one makes the share stutter, whatever the link carries.
//
// It is apart from what gives way on a tight link (`SizeLadder`, `Cadence`), each with a state of
// its own: two causes that shared their timers would undo each other's steps. The pipeline puts the
// smaller size and the lower rate of the two in force.
//
// Pure: the pipeline hands it the time and each frame's cost.

use std::time::{Duration, Instant};

use super::{DIVISORS, EncodeCost, RUNGS, area};

/// A frame's cost is averaged with this time constant.
const MEAN_OVER: Duration = Duration::from_millis(500);
/// Something gives way when the mean has been over this share of the time a frame may take for
/// `OVER_FOR` and `OVER_FRAMES` frames. The rest is for what is not measured: the capture's copy,
/// and threads that wait for a core.
const OVER_SHARE_OF_BUDGET: f64 = 0.85;
const OVER_FOR: Duration = Duration::from_secs(1);
const OVER_FRAMES: u32 = 10;
/// With more than this share of the time in work that a smaller picture does not save, the frame rate
/// gives way first.
const FIXED_SHARE_OF_BUDGET: f64 = 0.5;
/// At most one step down this often.
const DOWN_SPACING: Duration = Duration::from_secs(2);
/// Something comes back when, as far as can be told before, the mean would be within this share of the
/// time a frame may then take, and that has held for `ROOM_HELD`.
const ROOM_SHARE_OF_BUDGET: f64 = 0.70;
const ROOM_HELD: Duration = Duration::from_secs(5);
/// Nothing comes back sooner than this after any step. It doubles, up to the longest, each time what
/// came back had to go again within `UNDONE_WITHIN`, and is the shortest again once what came back
/// has stayed for `STAYED_FOR`.
const COOLDOWN: Duration = Duration::from_secs(10);
const LONGEST_COOLDOWN: Duration = Duration::from_secs(160);
const UNDONE_WITHIN: Duration = Duration::from_secs(30);
const STAYED_FOR: Duration = Duration::from_secs(120);
/// For a share that asked for detail the frame rate gives way down to this many frames a second, then
/// the size: with fewer, a smaller picture reads better.
const DETAIL_LEAST_FPS: f64 = 10.0;

/// One encoded frame, and what it was encoded under.
#[derive(Clone, Copy, Debug)]
pub(super) struct Turn {
    pub now: Instant,
    pub cost: EncodeCost,
    /// The time between two of the producer's frames.
    pub interval: Duration,
    /// The frame rate divisor in force.
    pub divisor: u32,
    /// The rung in force.
    pub rung: usize,
    /// The sizes the frame is encoded at under each of `RUNGS`.
    pub sizes: [(u32, u32); RUNGS.len()],
    /// The share asked for motion: its size gives way before its frame rate.
    pub motion: bool,
}

/// What gave way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Size,
    Rate,
}

#[derive(Debug)]
pub(super) struct EncodeLoad {
    /// The index into `RUNGS` that encoding asks for.
    rung: usize,
    /// The index into `DIVISORS` that encoding asks for.
    slow: usize,
    /// What gave way and has not come back, the last at the end: that comes back first.
    given: Vec<Step>,
    /// When the last frame was, and the means then, in milliseconds: all of the cost, and its fixed
    /// part.
    mean: Option<(Instant, f64, f64)>,
    /// Since when the mean has been over, and for how many frames.
    pub(super) over: Option<(Instant, u32)>,
    /// Since when there has been room for what comes back next.
    pub(super) room_since: Option<Instant>,
    /// When the last step was, down or up.
    pub(super) changed: Option<Instant>,
    went_down: Option<Instant>,
    /// When something last came back, while nothing has given way since.
    came_back: Option<Instant>,
    cooldown: Duration,
}

impl Default for EncodeLoad {
    fn default() -> Self {
        EncodeLoad {
            rung: 0,
            slow: 0,
            given: Vec::new(),
            mean: None,
            over: None,
            room_since: None,
            changed: None,
            went_down: None,
            came_back: None,
            cooldown: COOLDOWN,
        }
    }
}

impl EncodeLoad {
    pub(super) fn rung(&self) -> usize {
        self.rung
    }

    pub(super) fn divisor(&self) -> u32 {
        DIVISORS[self.slow]
    }

    /// The mean and the times over it and with room start afresh; what gave way stays, and so does
    /// the time until it may come back.
    pub(super) fn restart(&mut self) {
        self.mean = None;
        self.over = None;
        self.room_since = None;
    }

    /// After an encoded frame: the step taken, if one was due.
    pub(super) fn update(&mut self, turn: &Turn) -> Option<Step> {
        let now = turn.now;
        let since = |at: Instant| now.saturating_duration_since(at);
        let (total, fixed) = self.average(now, turn.cost);
        let interval = ms(turn.interval);
        let budget = interval * f64::from(turn.divisor);

        if self.came_back.is_some_and(|at| since(at) >= STAYED_FOR) {
            self.came_back = None;
            self.cooldown = COOLDOWN;
        }

        if total > OVER_SHARE_OF_BUDGET * budget {
            self.over.get_or_insert((now, 0)).1 += 1;
        } else {
            self.over = None;
        }
        let over = self.over.is_some_and(|(at, frames)| since(at) >= OVER_FOR && frames >= OVER_FRAMES);
        if over
            && self.went_down.is_none_or(|at| since(at) >= DOWN_SPACING)
            && let Some(step) = self.give_way(turn, fixed > FIXED_SHARE_OF_BUDGET * budget)
        {
            if self.came_back.take().is_some_and(|at| since(at) <= UNDONE_WITHIN) {
                self.cooldown = (self.cooldown * 2).min(LONGEST_COOLDOWN);
            }
            self.given.push(step);
            self.went_down = Some(now);
            return Some(self.stepped(turn, step, total, budget));
        }

        let back = self.comes_back(&turn.sizes);
        let room = back.is_some_and(|(step, to)| match step {
            Step::Size => {
                let grows = area(turn.sizes[to]) as f64 / area(turn.sizes[turn.rung]).max(1) as f64;
                total * grows <= ROOM_SHARE_OF_BUDGET * interval * f64::from(self.divisor())
            }
            Step::Rate => total <= ROOM_SHARE_OF_BUDGET * interval * f64::from(DIVISORS[to]),
        });
        if !room {
            self.room_since = None;
            return None;
        }
        let (step, to) = back?;
        let held = since(*self.room_since.get_or_insert(now)) >= ROOM_HELD;
        if !held || self.changed.is_some_and(|at| since(at) < self.cooldown) {
            return None;
        }
        match step {
            Step::Size => self.rung = to,
            Step::Rate => self.slow = to,
        }
        if self.given.last() == Some(&step) {
            self.given.pop();
        }
        self.came_back = Some(now);
        Some(self.stepped(turn, step, total, budget))
    }

    /// The means with `cost` in them.
    fn average(&mut self, now: Instant, cost: EncodeCost) -> (f64, f64) {
        let (total, fixed) = (ms(cost.total), ms(cost.fixed));
        let (total, fixed) = self.mean.map_or((total, fixed), |(at, mean_total, mean_fixed)| {
            let weight = 1.0 - (-now.saturating_duration_since(at).as_secs_f64() / MEAN_OVER.as_secs_f64()).exp();
            (mean_total + weight * (total - mean_total), mean_fixed + weight * (fixed - mean_fixed))
        });
        self.mean = Some((now, total, fixed));
        (total, fixed)
    }

    /// Takes the step down there is, from what is in force: the size, or the frame rate.
    fn give_way(&mut self, turn: &Turn, size_saves_little: bool) -> Option<Step> {
        let smaller = (turn.rung + 1..RUNGS.len()).find(|&i| area(turn.sizes[i]) < area(turn.sizes[turn.rung]));
        let slower = DIVISORS.iter().position(|&divisor| divisor > turn.divisor);
        let size = smaller.map(|to| (Step::Size, to));
        let rate = slower.map(|to| (Step::Rate, to));
        // An interval in whole nanoseconds may be a little over the rate's.
        let reads_well = |&(_, to): &(Step, usize)| 1000.0 / ms(turn.interval) / f64::from(DIVISORS[to]) >= DETAIL_LEAST_FPS - 1e-3;
        let (step, to) = if size_saves_little {
            rate.or(size)
        } else if turn.motion {
            size.or(rate)
        } else {
            rate.filter(reads_well).or(size).or(rate)
        }?;
        match step {
            Step::Size => self.rung = to,
            Step::Rate => self.slow = to,
        }
        Some(step)
    }

    /// What comes back next, and the index it goes to: the last that gave way. A step down goes from
    /// the size and rate in force, and so past what the link asked for then; that is left to come back
    /// when nothing else is.
    fn comes_back(&self, sizes: &[(u32, u32); RUNGS.len()]) -> Option<(Step, usize)> {
        let size = (self.rung > 0).then(|| {
            // The nearest rung that makes the picture larger (the first of those with its size), or
            // the first of all when none does.
            let larger = (0..self.rung).rev().find(|&i| area(sizes[i]) > area(sizes[self.rung]));
            (Step::Size, larger.and_then(|up| (0..=up).find(|&i| area(sizes[i]) == area(sizes[up]))).unwrap_or(0))
        });
        let rate = (self.slow > 0).then(|| (Step::Rate, self.slow - 1));
        match self.given.last() {
            Some(Step::Rate) => rate.or(size),
            _ => size.or(rate),
        }
    }

    fn stepped(&mut self, turn: &Turn, step: Step, mean_ms: f64, budget_ms: f64) -> Step {
        tracing::info!(?step, cap = ?RUNGS[self.rung], divisor = self.divisor(), size = ?turn.sizes[turn.rung], mean_ms, budget_ms, "encoding time: step");
        self.changed = Some(turn.now);
        self.over = None;
        self.room_since = None;
        step
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: [(u32, u32); 3] = [(1920, 1080), (1280, 720), (960, 540)];

    /// A share whose encoder costs what a test says, in a time of its own: frame after frame at the
    /// rate in force, each handed to the rule. The first frame after a new size is left out, as the
    /// pipeline does.
    struct Share {
        load: EncodeLoad,
        now: Instant,
        /// The time since the start.
        at: Duration,
        fps: u32,
        motion: bool,
        sizes: [(u32, u32); 3],
        opened: bool,
        /// Each step: when, what, and the size and divisor in force after it.
        steps: Vec<(Duration, Step, (u32, u32), u32)>,
    }

    impl Share {
        fn new(fps: u32, motion: bool) -> Share {
            Share { load: EncodeLoad::default(), now: Instant::now(), at: Duration::ZERO, fps, motion, sizes: HD, opened: true, steps: Vec::new() }
        }

        /// `seconds` of frames, each costing what `cost` says for the size it is encoded at: all of
        /// it and the fixed part, in milliseconds.
        fn run(&mut self, seconds: f64, mut cost: impl FnMut((u32, u32)) -> (f64, f64)) {
            let end = self.at + Duration::from_secs_f64(seconds);
            let interval = Duration::from_nanos(1_000_000_000 / u64::from(self.fps));
            while self.at < end {
                let size = self.sizes[self.load.rung()];
                let (total, fixed) = cost(size);
                if std::mem::take(&mut self.opened) {
                    self.load.restart();
                } else {
                    let turn = Turn {
                        now: self.now + self.at,
                        cost: EncodeCost { total: Duration::from_secs_f64(total / 1000.0), fixed: Duration::from_secs_f64(fixed / 1000.0) },
                        interval,
                        divisor: self.load.divisor(),
                        rung: self.load.rung(),
                        sizes: self.sizes,
                        motion: self.motion,
                    };
                    if let Some(step) = self.load.update(&turn) {
                        self.steps.push((self.at, step, self.sizes[self.load.rung()], self.load.divisor()));
                    }
                    self.opened = self.sizes[self.load.rung()] != size;
                }
                self.at += interval * self.load.divisor();
            }
        }

        /// What gave way or came back, without the times.
        fn taken(&self) -> Vec<(Step, (u32, u32), u32)> {
            self.steps.iter().map(|&(_, step, size, divisor)| (step, size, divisor)).collect()
        }
    }

    /// `ms_1080p` for a 1920x1080 picture and as much less for a smaller one as it has fewer pixels.
    fn by_area(ms_1080p: f64) -> impl Fn((u32, u32)) -> (f64, f64) {
        move |size| (ms_1080p * area(size) as f64 / area(HD[0]) as f64, 0.0)
    }

    fn assert_near(at: Duration, seconds: f64) {
        assert!((at.as_secs_f64() - seconds).abs() < 0.1, "{at:?}, not {seconds} s");
    }

    #[test]
    fn motion_that_encodes_too_slowly_goes_to_720p_after_a_second_and_stays_there() {
        // 16 ms of 16.7 at 1080p, 7.1 at 720p: 1080p is over 0.7 of the time by what 720p says too.
        let mut share = Share::new(60, true);
        share.run(600.0, by_area(16.0));
        assert_eq!(share.taken(), [(Step::Size, HD[1], 1)]);
        assert_near(share.steps[0].0, 1.0);
    }

    #[test]
    fn the_size_comes_back_after_5_s_of_room_and_not_before_the_cooldown() {
        // At 720p 5 ms: 11.25 at 1080p, within 0.7 of 16.7. Room at once, so the 10 s count.
        let cost = |size| (if size == HD[0] { 16.0 } else { 5.0 }, 0.0);
        let mut share = Share::new(60, true);
        share.run(1.5, cost);
        assert_eq!(share.taken(), [(Step::Size, HD[1], 1)]);
        let down = share.steps[0].0;
        share.run(9.9, cost);
        assert_eq!(share.taken()[1..], [(Step::Size, HD[0], 1)]);
        assert_near(share.steps[1].0 - down, 10.0);

        // Room only 20 s later, the cooldown long over: the 5 s count, from when the mean has come
        // down to it (1.25 s).
        let mut share = Share::new(60, true);
        share.run(20.0, by_area(16.0));
        share.run(6.0, |_| (5.0, 0.0));
        assert_eq!(share.taken().len(), 1);
        share.run(1.0, |_| (5.0, 0.0));
        assert_eq!(share.taken()[1..], [(Step::Size, HD[0], 1)]);
        assert_near(share.steps[1].0, 26.25);
    }

    #[test]
    fn detail_gives_up_frames_down_to_10_a_second_then_size_then_the_other_frames() {
        // 30 a second. Each step is enough for what the frame costs then, until it costs more.
        let mut share = Share::new(30, false);
        share.run(5.0, |_| (40.0, 0.0));
        assert_eq!(share.taken(), [(Step::Rate, HD[0], 2)]);
        share.run(5.0, |_| (60.0, 0.0));
        assert_eq!(share.taken()[1..], [(Step::Rate, HD[0], 3)]);
        // One in four would be 7.5 a second: the size gives way, as long as there is a smaller one.
        share.run(20.0, |_| (95.0, 0.0));
        assert_eq!(share.taken()[2..], [(Step::Size, HD[1], 3), (Step::Size, HD[2], 3), (Step::Rate, HD[2], 4)]);
        // 2 s at least between two steps down.
        assert!(share.steps.windows(2).all(|w| w[1].0 - w[0].0 >= DOWN_SPACING), "{:?}", share.steps);
        // With the time gone they come back, the last first.
        share.run(200.0, |_| (5.0, 0.0));
        assert_eq!(share.taken()[5..], [(Step::Rate, HD[2], 3), (Step::Size, HD[1], 3), (Step::Size, HD[0], 3), (Step::Rate, HD[0], 2), (Step::Rate, HD[0], 1)]);
    }

    #[test]
    fn a_cost_that_swings_around_the_mean_changes_nothing() {
        let mut share = Share::new(60, true);
        let mut frame = 0;
        share.run(300.0, |_| {
            frame += 1;
            (1000.0 / 60.0 * if frame % 2 == 0 { 0.6 } else { 0.9 }, 0.0)
        });
        assert_eq!(share.taken(), []);
    }

    #[test]
    fn a_size_that_never_fits_is_tried_ever_less_often_down_to_every_160_s() {
        // 720p says that 1080p would take 9 ms, and it takes 16.
        let cost = |size| (if size == HD[0] { 16.0 } else { 4.0 }, 0.0);
        let mut share = Share::new(60, true);
        share.run(900.0, cost);
        let mut waits = Vec::new();
        for pair in share.steps.windows(2) {
            let ((down, ..), (up, _, size, _)) = (pair[0], pair[1]);
            if size == HD[0] {
                waits.push((up - down).as_secs_f64().round() as u64);
            } else {
                // Each time it goes again as soon as it may: a second, or 2 s after the last time.
                assert!(up - down <= Duration::from_millis(2100), "{:?}", up - down);
            }
        }
        assert_eq!(waits, [10, 20, 40, 80, 160, 160, 160, 160]);
        // The machine is free again: it comes back, and once that has held for 2 minutes the next
        // time is 10 s after a step again.
        share.run(300.0, |_| (4.0, 0.0));
        let steps = share.steps.len();
        share.run(2.5, |_| (16.0, 0.0));
        share.run(20.0, |_| (4.0, 0.0));
        assert_eq!(share.taken()[steps..], [(Step::Size, HD[1], 1), (Step::Size, HD[0], 1)]);
        assert_near(share.steps[steps + 1].0 - share.steps[steps].0, 10.0);
    }

    #[test]
    fn work_a_smaller_picture_does_not_save_costs_frames_and_not_size() {
        // 15 ms of 16.7, 10 of them for reading the picture (0.6 of the time).
        let mut share = Share::new(60, true);
        share.run(30.0, |_| (15.0, 10.0));
        // One in two: 33.3 ms a frame, and 15 is over 0.7 of what one in one leaves.
        assert_eq!(share.taken(), [(Step::Rate, HD[0], 2)]);
    }

    #[test]
    fn a_rung_that_makes_no_smaller_picture_is_skipped_down_and_up() {
        // A 1280x720 window: only 960x540 is smaller.
        let mut share = Share::new(60, true);
        share.sizes = [HD[1], HD[1], HD[2]];
        share.run(5.0, |size| (if size == HD[1] { 16.0 } else { 9.0 }, 0.0));
        assert_eq!(share.load.rung(), 2);
        share.run(20.0, |_| (2.0, 0.0));
        assert_eq!(share.load.rung(), 0);
        assert_eq!(share.taken()[1..], [(Step::Size, HD[1], 1)]);
    }

    #[test]
    fn a_second_over_counts_only_with_10_frames_in_it() {
        // One frame in five of a second: the tenth after the first comes at 2.2 s.
        let mut load = EncodeLoad::default();
        let start = Instant::now();
        let turn = |n: u32| Turn {
            now: start + Duration::from_millis(200) * n,
            cost: EncodeCost { total: Duration::from_millis(16), fixed: Duration::ZERO },
            interval: Duration::from_nanos(16_666_666),
            divisor: 1,
            rung: 0,
            sizes: HD,
            motion: true,
        };
        assert!((0..9).all(|n| load.update(&turn(n)).is_none()));
        assert_eq!(load.update(&turn(9)), Some(Step::Size));
    }

    #[test]
    fn starting_afresh_forgets_the_time_over_and_keeps_what_gave_way() {
        let mut share = Share::new(60, true);
        share.run(1.5, by_area(16.0));
        assert_eq!(share.load.rung(), 1);
        // 0.9 s over at 720p, then a still screen; 0.9 s over again.
        for _ in 0..2 {
            share.run(0.9, |_| (16.0, 0.0));
            share.load.restart();
        }
        assert_eq!((share.taken().len(), share.load.rung()), (1, 1));
    }

    #[test]
    fn network_cadence_divisor_does_not_lift_cpu_size_cap() {
        let mut load = EncodeLoad::default();
        let start = Instant::now();
        let interval = Duration::from_nanos(16_666_666);
        // Step down from 1080p to 720p under CPU load (divisor stays 1).
        for n in 0..20u32 {
            let turn = Turn {
                now: start + Duration::from_millis(100) * n,
                cost: EncodeCost { total: Duration::from_millis(16), fixed: Duration::ZERO },
                interval,
                divisor: 1,
                rung: load.rung(),
                sizes: HD,
                motion: true,
            };
            load.update(&turn);
        }
        assert_eq!(load.rung(), 1);
        assert_eq!(load.divisor(), 1);

        // Network congestion slows Cadence to divisor 2, while 720p still takes 6 ms
        // (projected 1080p = 6 * 2.25 = 13.5 ms, above 0.70 * 16.667 = 11.67 ms).
        // EncodeLoad must keep the size cap at 720p instead of counting Cadence's divisor.
        for n in 0..20u32 {
            let turn = Turn {
                now: start + Duration::from_secs(15) + Duration::from_secs(1) * n,
                cost: EncodeCost { total: Duration::from_millis(6), fixed: Duration::ZERO },
                interval,
                divisor: 2,
                rung: load.rung(),
                sizes: HD,
                motion: true,
            };
            load.update(&turn);
        }
        assert_eq!(load.rung(), 1, "Cadence divisor must not give EncodeLoad headroom to lift its CPU size cap");
    }
}
