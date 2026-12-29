// The counting output on a picture type of the tests' own and a clock the tests drive.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use pylon_video_output::{BufferKey, ColorDescription, FrameOutput, Picture, PresentedFrame, Rect, SinkId};

use super::{CAPTURE_BUCKETS, Clock, CountingOutput, Counts, SIZES_KEPT, STAY_BUCKETS, SinkCounts, SizeSeen};

/// A picture that only describes itself, and counts its drops where a test asks.
struct TestPicture {
    sink: SinkId,
    width: u32,
    height: u32,
    capture_time: Option<SystemTime>,
    dropped: Option<Arc<AtomicUsize>>,
}

impl Drop for TestPicture {
    fn drop(&mut self) {
        if let Some(dropped) = &self.dropped {
            dropped.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl Picture for TestPicture {
    fn sink(&self) -> SinkId {
        self.sink
    }

    fn buffer_key(&self) -> BufferKey {
        let (coded_width, coded_height) = self.coded_size();
        BufferKey { pool_generation: 0, surface_id: 0, coded_width, coded_height }
    }

    fn coded_size(&self) -> (u32, u32) {
        (self.width, self.height.next_multiple_of(16))
    }

    fn visible(&self) -> Rect {
        Rect { x: 0, y: 0, width: self.width, height: self.height }
    }

    fn color(&self) -> ColorDescription {
        ColorDescription { primaries: 1, transfer: 1, matrix: 1, full_range: false }
    }

    fn key(&self) -> bool {
        false
    }

    fn rtp_time(&self) -> u32 {
        0
    }

    fn capture_time(&self) -> Option<SystemTime> {
        self.capture_time
    }

    fn arrival(&self) -> Instant {
        Instant::now()
    }

    fn decoded(&self) -> Instant {
        Instant::now()
    }

    fn decode_time(&self) -> Duration {
        Duration::ZERO
    }
}

/// Both clocks, moved together by the test.
#[derive(Clone)]
struct DrivenClock(Arc<Mutex<(Instant, SystemTime)>>);

impl DrivenClock {
    fn new(now: Instant, wall: SystemTime) -> DrivenClock {
        DrivenClock(Arc::new(Mutex::new((now, wall))))
    }

    fn advance_us(&self, us: u64) {
        let mut clocks = self.0.lock().unwrap();
        clocks.0 += Duration::from_micros(us);
        clocks.1 += Duration::from_micros(us);
    }
}

impl Clock for DrivenClock {
    fn now(&self) -> Instant {
        self.0.lock().unwrap().0
    }

    fn wall(&self) -> SystemTime {
        self.0.lock().unwrap().1
    }
}

struct Rig {
    epoch: Instant,
    clock: DrivenClock,
    output: CountingOutput<DrivenClock>,
    counts: Counts,
    frame: u64,
}

impl Rig {
    fn new() -> Rig {
        let epoch = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let clock = DrivenClock::new(epoch, wall);
        let (output, counts) = CountingOutput::with_clock(epoch, clock.clone());
        Rig { epoch, clock, output, counts, frame: 0 }
    }

    /// Microseconds since the epoch on the driven clock.
    fn now_us(&self) -> u64 {
        self.clock.now().duration_since(self.epoch).as_micros() as u64
    }

    /// Hands out a picture due at the clock's current moment, numbered after the one before.
    fn present(&mut self, sink: SinkId, size: (u32, u32)) {
        self.present_with(sink, size, 0, None);
    }

    /// Hands out a picture whose moment is `late_us` before the clock's, captured as given.
    fn present_with(&mut self, sink: SinkId, size: (u32, u32), late_us: i64, capture_time: Option<SystemTime>) {
        self.frame += 1;
        let now = self.clock.now();
        let presentation = if late_us >= 0 {
            now - Duration::from_micros(late_us as u64)
        } else {
            now + Duration::from_micros(late_us.unsigned_abs())
        };
        let timestamp_us = presentation.duration_since(self.epoch).as_micros() as u64;
        self.present_raw(sink, size, self.frame, presentation, timestamp_us, capture_time);
    }

    fn present_raw(&mut self, sink: SinkId, size: (u32, u32), frame: u64, presentation: Instant, timestamp_us: u64, capture_time: Option<SystemTime>) {
        let picture = TestPicture { sink, width: size.0, height: size.1, capture_time, dropped: None };
        self.output.present(PresentedFrame { frame, presentation, timestamp_us, picture });
    }

    fn sink(&self, sink: SinkId) -> SinkCounts {
        self.counts.snapshot().into_iter().find(|c| c.sink == sink).expect("the sink is in the snapshot")
    }
}

const HD: (u32, u32) = (1920, 1080);

#[test]
fn a_picture_handed_out_is_dropped_before_present_returns_and_counted() {
    let mut rig = Rig::new();
    let dropped = Arc::new(AtomicUsize::new(0));
    let picture = TestPicture { sink: SinkId(1), width: 64, height: 36, capture_time: None, dropped: Some(dropped.clone()) };
    let now = rig.clock.now();
    rig.output.present(PresentedFrame { frame: 1, presentation: now, timestamp_us: 0, picture });
    assert_eq!(dropped.load(Ordering::Acquire), 1);
    assert_eq!(rig.sink(SinkId(1)).pictures, 1);
}

#[test]
fn stays_give_the_longest_the_long_ones_with_their_total_and_a_histogram_by_millisecond() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    // Hand-outs 16.7, 16.7, 33.3, 133.3, 16.7, 100.0 and 100.5 ms apart.
    rig.present(sink, HD);
    for stay_us in [16_667, 16_667, 33_333, 133_333, 16_667, 100_000, 100_500] {
        rig.clock.advance_us(stay_us);
        rig.present(sink, HD);
    }
    let counts = rig.sink(sink);
    assert_eq!(counts.pictures, 8);
    assert_eq!(counts.stays, 7);
    assert_eq!(counts.stay_longest_us, 133_333);
    assert_eq!(counts.long_stays, 2, "over 100 ms: 133.3 and 100.5, not 100.0");
    assert_eq!(counts.long_stays_total_us, 133_333 + 100_500);
    assert_eq!(counts.stay_histogram.len(), STAY_BUCKETS + 1);
    let mut want = vec![0u64; STAY_BUCKETS + 1];
    want[16] = 3;
    want[33] = 1;
    want[STAY_BUCKETS] = 3;
    assert_eq!(counts.stay_histogram, want);
}

#[test]
fn lateness_gives_the_latest_hand_out_and_counts_those_over_5_ms() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    for late_us in [0, 3_000, 7_500, -2_000, 5_000, 5_001] {
        rig.clock.advance_us(16_667);
        rig.present_with(sink, HD, late_us, None);
    }
    let counts = rig.sink(sink);
    assert_eq!(counts.late_most_us, Some(7_500));
    assert_eq!(counts.late, 2);
}

#[test]
fn hand_outs_that_all_came_early_give_a_negative_latest() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    for late_us in [-4_000, -1_500] {
        rig.clock.advance_us(16_667);
        rig.present_with(sink, HD, late_us, None);
    }
    assert_eq!(rig.sink(sink).late_most_us, Some(-1_500));
    assert_eq!(rig.sink(sink).late, 0);
}

#[test]
fn pictures_in_order_count_none_out_of_order() {
    let mut rig = Rig::new();
    for _ in 0..50 {
        rig.clock.advance_us(16_667);
        rig.present(SinkId(1), HD);
    }
    assert_eq!(rig.sink(SinkId(1)).out_of_order, 0);
}

#[test]
fn a_timestamp_or_a_frame_number_that_does_not_increase_counts_out_of_order() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    let at = |ms: u64| rig.epoch + Duration::from_millis(ms);
    let (t10, t20, t30, t40) = (at(10), at(20), at(30), at(40));
    rig.present_raw(sink, HD, 1, t10, 10_000, None);
    // The same timestamp again, then an earlier one, then a frame number that went back.
    rig.present_raw(sink, HD, 2, t10, 10_000, None);
    rig.present_raw(sink, HD, 3, t20, 5_000, None);
    rig.present_raw(sink, HD, 1, t30, 30_000, None);
    rig.present_raw(sink, HD, 4, t40, 40_000, None);
    assert_eq!(rig.sink(sink).out_of_order, 3);
}

#[test]
fn each_size_is_kept_with_the_moment_it_began() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    rig.clock.advance_us(1_000);
    rig.present(sink, HD);
    rig.clock.advance_us(16_667);
    rig.present(sink, HD);
    rig.clock.advance_us(16_667);
    let small_at = rig.now_us();
    rig.present(sink, (1280, 720));
    rig.clock.advance_us(16_667);
    let back_at = rig.now_us();
    rig.present(sink, HD);
    let counts = rig.sink(sink);
    assert_eq!(
        counts.sizes,
        vec![
            SizeSeen { width: 1920, height: 1080, since_us: 1_000 },
            SizeSeen { width: 1280, height: 720, since_us: small_at },
            SizeSeen { width: 1920, height: 1080, since_us: back_at },
        ]
    );
    assert_eq!(counts.sizes_not_kept, 0);
}

#[test]
fn sizes_past_the_first_and_32_changes_are_only_counted() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    // The first size and 40 changes.
    for i in 0..41u32 {
        rig.clock.advance_us(16_667);
        rig.present(sink, (640 + 2 * i, 360));
    }
    let counts = rig.sink(sink);
    assert_eq!(counts.sizes.len(), SIZES_KEPT);
    assert_eq!(counts.sizes.last().map(|s| s.width), Some(640 + 2 * (SIZES_KEPT as u32 - 1)));
    assert_eq!(counts.sizes_not_kept, 41 - SIZES_KEPT as u64);
}

#[test]
fn the_last_size_is_said_past_the_sizes_kept_and_over_a_reset_with_the_moment_it_began() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    for i in 0..41u32 {
        rig.clock.advance_us(16_667);
        rig.present(sink, (640 + 2 * i, 360));
    }
    let began = rig.now_us();
    let first = rig.counts.take().remove(0);
    assert_eq!(first.last_size, Some(SizeSeen { width: 720, height: 360, since_us: began }), "the size not kept is the last one");
    // The next taking lists that size again as its first, and its last size is still the one
    // that began before the reset.
    rig.clock.advance_us(16_667);
    let again_at = rig.now_us();
    rig.present(sink, (720, 360));
    let next = rig.counts.take().remove(0);
    assert_eq!(next.sizes, vec![SizeSeen { width: 720, height: 360, since_us: again_at }]);
    assert_eq!((next.sizes_not_kept, next.last_size), (0, Some(SizeSeen { width: 720, height: 360, since_us: began })));
}

#[test]
fn capture_to_hand_out_gives_least_most_and_a_histogram_over_pictures_with_a_capture_time() {
    let mut rig = Rig::new();
    let sink = SinkId(1);
    // Captured 40, 55, 120 and 640 ms before the hand-out, one 3 ms after it, one with no time.
    for before_ms in [Some(40i64), Some(55), None, Some(120), Some(-3), Some(640)] {
        rig.clock.advance_us(16_667);
        let wall = rig.clock.wall();
        let captured = before_ms.map(|ms| {
            if ms >= 0 { wall - Duration::from_millis(ms as u64) } else { wall + Duration::from_millis(ms.unsigned_abs()) }
        });
        rig.present_with(sink, HD, 0, captured);
    }
    let counts = rig.sink(sink);
    assert_eq!(counts.pictures, 6);
    assert_eq!(counts.captured, 5);
    assert_eq!(counts.capture_least_us, Some(-3_000));
    assert_eq!(counts.capture_most_us, Some(640_000));
    assert_eq!(counts.capture_negative, 1);
    let mut want = vec![0u64; CAPTURE_BUCKETS + 1];
    want[8] = 1;
    want[11] = 1;
    want[24] = 1;
    want[CAPTURE_BUCKETS] = 1;
    assert_eq!(counts.capture_histogram, want);
}

#[test]
fn the_first_hand_out_is_given_in_microseconds_since_the_epoch() {
    let mut rig = Rig::new();
    rig.clock.advance_us(2_500_000);
    rig.present(SinkId(1), HD);
    rig.clock.advance_us(16_667);
    rig.present(SinkId(1), HD);
    assert_eq!(rig.sink(SinkId(1)).first_handout_us, Some(2_500_000));
}

#[test]
fn a_sink_removed_and_added_again_counts_the_removal_and_no_stay_over_the_time_it_was_gone() {
    let mut rig = Rig::new();
    let sink = SinkId(4);
    rig.present(sink, HD);
    rig.clock.advance_us(16_667);
    rig.present(sink, HD);
    FrameOutput::<TestPicture>::sink_removed(&mut rig.output, sink);
    let gone = rig.sink(sink);
    assert!(!gone.active);
    assert_eq!(gone.sink_removed, 1);

    rig.clock.advance_us(5_000_000);
    rig.present(sink, HD);
    rig.clock.advance_us(33_333);
    rig.present(sink, HD);
    let back = rig.sink(sink);
    assert!(back.active);
    assert_eq!(back.sink_removed, 1);
    assert_eq!(back.pictures, 4);
    assert_eq!(back.stays, 2, "16.7 ms before the removal and 33.3 ms after it");
    assert_eq!(back.stay_longest_us, 33_333);
    assert_eq!(back.long_stays, 0);
    assert_eq!(back.out_of_order, 0);
}

#[test]
fn two_sinks_at_once_are_counted_apart() {
    let mut rig = Rig::new();
    let (webcam, share) = (SinkId(2), SinkId(7));
    for i in 0..60u64 {
        rig.clock.advance_us(16_667);
        rig.present(share, HD);
        if i % 2 == 0 {
            rig.present(webcam, (640, 360));
        }
    }
    let snapshot = rig.counts.snapshot();
    assert_eq!(snapshot.iter().map(|c| c.sink).collect::<Vec<_>>(), vec![webcam, share]);
    let (w, s) = (&snapshot[0], &snapshot[1]);
    assert_eq!((w.pictures, s.pictures), (30, 60));
    assert_eq!((w.stays, s.stays), (29, 59));
    assert_eq!(w.stay_histogram[33], 29);
    assert_eq!(s.stay_histogram[16], 59);
    assert_eq!(w.sizes.iter().map(|z| (z.width, z.height)).collect::<Vec<_>>(), vec![(640, 360)]);
    assert_eq!(s.sizes.iter().map(|z| (z.width, z.height)).collect::<Vec<_>>(), vec![HD]);
    assert_eq!((w.out_of_order, s.out_of_order), (0, 0));
}

#[test]
fn a_reset_zeroes_the_figures_forgets_removed_sinks_and_measures_the_next_stay_from_the_picture_before() {
    let mut rig = Rig::new();
    let (kept, gone) = (SinkId(1), SinkId(2));
    rig.present(kept, HD);
    rig.present(gone, HD);
    rig.clock.advance_us(16_667);
    rig.present(kept, HD);
    FrameOutput::<TestPicture>::sink_removed(&mut rig.output, gone);

    let taken = rig.counts.take();
    assert_eq!(taken.len(), 2);
    let after = rig.counts.snapshot();
    assert_eq!(after.len(), 1);
    let zero = &after[0];
    assert_eq!(zero.sink, kept);
    assert_eq!((zero.pictures, zero.stays, zero.first_handout_us), (0, 0, None));
    assert!(zero.sizes.is_empty());
    assert!(zero.stay_histogram.iter().all(|&n| n == 0));

    rig.clock.advance_us(33_333);
    let at = rig.now_us();
    rig.present(kept, HD);
    let counts = rig.sink(kept);
    assert_eq!(counts.pictures, 1);
    assert_eq!(counts.stays, 1);
    assert_eq!(counts.stay_histogram[33], 1);
    assert_eq!(counts.first_handout_us, Some(at));
    assert_eq!(counts.sizes, vec![SizeSeen { width: 1920, height: 1080, since_us: at }]);

    rig.counts.reset();
    assert_eq!(rig.sink(kept).pictures, 0);
}

#[test]
fn snapshots_read_while_another_thread_presents_see_counts_that_only_grow_to_the_total() {
    const PICTURES: u64 = 20_000;
    let epoch = Instant::now();
    let (mut output, counts) = CountingOutput::new(epoch);
    let done = Arc::new(AtomicBool::new(false));
    let presenter_done = done.clone();
    // Half way the presenter waits until the reader has seen a snapshot taken part way through,
    // so that one is read however the two threads are scheduled.
    let (seen_part_way, go_on) = std::sync::mpsc::channel::<()>();
    let presenter = std::thread::spawn(move || {
        for frame in 1..=PICTURES {
            if frame == PICTURES / 2 + 1 {
                go_on.recv().unwrap();
            }
            let picture = TestPicture { sink: SinkId(1), width: 1920, height: 1080, capture_time: None, dropped: None };
            let presentation = Instant::now();
            let timestamp_us = frame * 16_667;
            output.present(PresentedFrame { frame, presentation, timestamp_us, picture });
        }
        presenter_done.store(true, Ordering::Release);
    });
    let mut seen = 0;
    let mut part_way = 0;
    while !done.load(Ordering::Acquire) {
        if let Some(c) = counts.snapshot().first() {
            assert!(c.pictures >= seen, "{} after {seen}", c.pictures);
            assert_eq!(c.stays, c.pictures - 1);
            seen = c.pictures;
            if c.pictures < PICTURES {
                if part_way == 0 {
                    seen_part_way.send(()).unwrap();
                }
                part_way += 1;
            }
        }
    }
    presenter.join().unwrap();
    let last = counts.snapshot();
    assert_eq!(last[0].pictures, PICTURES);
    assert_eq!(last[0].out_of_order, 0);
    assert!(part_way > 0, "a snapshot taken part way through was read");
}
