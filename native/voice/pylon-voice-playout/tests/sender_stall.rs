// A share's sound after its sender stalls for 300 ms (its packets late, none lost): the stream
// runs dry, the packet that ends the wait raises the target to its lateness, and the sound plays
// that much later until the raise is let go and the delay is brought back down. How long the
// raise is kept, how the delay comes down, and what must not get worse: stalls that come again
// and again. Stereo music without clean periods, notes with them, and a steady tone; driven
// clock, no device.

mod common;

use common::{
    Jitter, Network,
    stall::{
        Cause, Descent, Levels, ShareRun, ShareSound, arrivals, descent, every, lag_trace,
        play_share, stereo_music, stereo_notes, stereo_tone, summary,
    },
};
use pylon_voice_playout::PlayoutConfig;

/// 20 ms from the sender to the receiver, 1 ms of jitter.
fn quiet_path() -> Network {
    Network {
        base_ms: 20.0,
        jitter: Jitter::HalfNormal { sigma_ms: 1.0 },
        ..Network::clean()
    }
}

const STALL_AT_MS: f64 = 8_000.0;
const STALL_MS: f64 = 300.0;

/// One 300 ms sender stall at 8 s through a share's sound of `seconds`.
fn one_stall(sound: &ShareSound, seconds: f64) -> (ShareRun, Descent) {
    let arrivals = arrivals(&sound.sent, &[STALL_AT_MS], STALL_MS, quiet_path(), 7);
    let run = play_share(&arrivals, seconds, PlayoutConfig::stream_audio());
    let descent = descent(&run, &Levels::of(sound), STALL_AT_MS, STALL_MS);
    (run, descent)
}

fn sounds(seconds: f64) -> [(&'static str, ShareSound); 4] {
    [
        ("music", stereo_music(seconds, 5)),
        ("music 2", stereo_music(seconds, 11)),
        ("notes", stereo_notes(seconds, 5)),
        ("tone", stereo_tone(seconds)),
    ]
}

fn print_descent(name: &str, run: &ShareRun, d: &Descent) {
    let end = STALL_AT_MS + STALL_MS;
    println!(
        "{name}: lag before {:.1} ms, peak {:.1} ms; target back {:?} ms and lag back within 20 ms {:?} ms after the stall's end",
        d.before_ms, d.peak_ms, d.target_back_ms, d.back_ms
    );
    println!(
        "{name}: lag at the stall's end and each second after it: {:?}",
        d.each_second
            .iter()
            .map(|lag| lag.map(|lag| lag.round()))
            .collect::<Vec<_>>()
    );
    print!("{}", lag_trace(run, STALL_AT_MS - 200.0, end + 400.0, 20.0));
    print!("{}", lag_trace(run, end + 400.0, end + 20_000.0, 500.0));
}

/// The changes on the way down: from 100 ms after the stall's end (the packets held back have
/// all come by then) on.
fn way_down(d: &Descent) -> Vec<common::stall::Discontinuity> {
    let from = STALL_AT_MS + STALL_MS + 100.0;
    d.changes
        .iter()
        .filter(|c| c.at_ms >= from)
        .copied()
        .collect()
}

/// The most of `cause` in any second of `changes`: (ms, count).
fn most_in_a_second(changes: &[common::stall::Discontinuity], cause: Cause) -> (f64, u64) {
    let of: Vec<_> = changes.iter().filter(|c| c.cause == cause).collect();
    of.iter()
        .map(|first| {
            let within = of
                .iter()
                .filter(|c| c.at_ms >= first.at_ms && c.at_ms < first.at_ms + 1_000.0);
            within.fold((0.0, 0), |(ms, n), c| (ms + c.total_ms.abs(), n + c.count))
        })
        .fold((0.0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1)))
}

#[test]
fn after_one_300_ms_sender_stall_a_shares_sound_keeps_the_raised_target_at_most_2_s_and_is_back_within_20_ms_of_its_lag_within_6_s()
 {
    let mut failures = Vec::new();
    for (name, sound) in sounds(30.0) {
        let (run, d) = one_stall(&sound, 30.0);
        print_descent(name, &run, &d);
        // The stall lifts the lag by most of its length: the stream ran dry and waited.
        assert!(d.peak_ms >= d.before_ms + 250.0, "{name}: {d:?}");
        // One stall says little about the next: the share's sound, and the picture held to it,
        // should not stay a quarter of a second late for ten seconds after it. The raise is let
        // go after 2 s, and 4 s more bring the lag back, music with no clean period included.
        if d.target_back_ms.is_none_or(|ms| ms > 2_100.0) {
            failures.push(format!(
                "{name}: target raised for {:?} ms",
                d.target_back_ms
            ));
        }
        if d.back_ms.is_none_or(|ms| ms > 6_000.0) {
            failures.push(format!("{name}: lag back after {:?} ms", d.back_ms));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn on_the_way_down_after_a_sender_stall_a_shares_sound_skips_at_most_20_ms_at_a_time_repeats_nothing_takes_out_at_most_150_ms_by_periods_in_any_second_and_drops_one_frame_at_most_each_250_ms()
 {
    // The way down is heard, and the picture held to the sound plays faster by as much: a skip
    // of one frame at the most, nothing put back in, periods taken out at no more than 15 % of
    // a second, and frames dropped (where the sound has no clean period) one at a time and no
    // two within 250 ms (a pull is 10 ms, so two pulls 240 ms apart are as close as that allows).
    let mut failures = Vec::new();
    for (name, sound) in sounds(30.0) {
        let (_, d) = one_stall(&sound, 30.0);
        let down = way_down(&d);
        for c in &down {
            println!(
                "{name}: {:>8.0} ms {:?} x{} {:+.1} ms, {:.1} dB against the median ({})",
                c.at_ms,
                c.cause,
                c.count,
                c.total_ms,
                c.level_db,
                if c.loud() { "loud" } else { "quiet" }
            );
        }
        let largest = down.iter().map(|c| c.single_ms()).fold(0.0f64, f64::max);
        let largest_loud = down
            .iter()
            .filter(|c| c.loud())
            .map(|c| c.single_ms())
            .fold(0.0f64, f64::max);
        let periods = most_in_a_second(&down, Cause::PeriodsOut);
        let drops = most_in_a_second(&down, Cause::FrameDropped);
        let put_in: Vec<_> = down.iter().filter(|c| c.total_ms > 0.0).collect();
        println!(
            "{name}: largest skip or repeat {largest:.1} ms ({largest_loud:.1} ms in loud sound); most in any second: {:.0} ms by periods ({} cuts), {} frames dropped; time put in: {}",
            periods.0,
            periods.1,
            drops.1,
            put_in.len()
        );
        if largest > 20.0 {
            failures.push(format!("{name}: a skip or repeat of {largest:.1} ms"));
        }
        if !put_in.is_empty() {
            failures.push(format!("{name}: time put in on the way down: {put_in:?}"));
        }
        if periods.0 > 150.0 {
            failures.push(format!(
                "{name}: {:.0} ms taken out by periods in one second",
                periods.0
            ));
        }
        if drops.1 > 4 {
            failures.push(format!("{name}: {} frames dropped in one second", drops.1));
        }
        let dropped: Vec<_> = down
            .iter()
            .filter(|c| c.cause == Cause::FrameDropped)
            .collect();
        if let Some(c) = dropped.iter().find(|c| c.count > 1) {
            failures.push(format!("{name}: {} frames dropped in one pull", c.count));
        }
        if let Some(pair) = dropped
            .windows(2)
            .find(|pair| pair[1].at_ms - pair[0].at_ms < 240.0)
        {
            failures.push(format!(
                "{name}: frames dropped {:.0} ms apart",
                pair[1].at_ms - pair[0].at_ms
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn after_one_400_ms_or_500_ms_sender_stall_a_shares_sound_keeps_the_raised_target_at_most_2_s_and_is_back_within_20_ms_of_its_lag_within_6_s()
 {
    // The packets sent during a stall come all at once at its end. Over about a third of a
    // second they are more than the 3 % of the window's packets the percentile leaves out, and
    // in it they would keep the stall's excess in the target ten seconds whatever the raise's
    // hold: they count with the packet the stream ran dry for, and go with its raise.
    let sound = stereo_notes(24.0, 5);
    let mut failures = Vec::new();
    for stall_ms in [400.0, 500.0] {
        let arrivals = arrivals(&sound.sent, &[STALL_AT_MS], stall_ms, quiet_path(), 7);
        let run = play_share(&arrivals, 24.0, PlayoutConfig::stream_audio());
        let d = descent(&run, &Levels::of(&sound), STALL_AT_MS, stall_ms);
        println!(
            "stall {stall_ms} ms: lag before {:.1} ms, peak {:.1} ms; target back {:?} ms, lag back {:?} ms after the stall's end",
            d.before_ms, d.peak_ms, d.target_back_ms, d.back_ms
        );
        assert!(d.peak_ms >= d.before_ms + 300.0, "{stall_ms} ms: {d:?}");
        if d.target_back_ms.is_none_or(|ms| ms > 2_100.0) {
            failures.push(format!(
                "{stall_ms} ms stall: target raised for {:?} ms",
                d.target_back_ms
            ));
        }
        if d.back_ms.is_none_or(|ms| ms > 6_000.0) {
            failures.push(format!(
                "{stall_ms} ms stall: lag back after {:?} ms",
                d.back_ms
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A share's sound as it was when every dry spell kept its raise 10 s: a voice's settings but
/// the floor.
fn with_every_raise_kept_10_s() -> PlayoutConfig {
    PlayoutConfig {
        min_target_ms: 40,
        ..PlayoutConfig::default()
    }
}

#[test]
fn three_hundred_ms_sender_stalls_every_3_8_or_15_s_are_heard_at_most_once_more_in_a_shares_sound_than_with_every_raise_kept_10_s()
 {
    // A path that stalls again and again needs the raised target kept: with the raise kept 10 s
    // these stalls run the stream dry 4 or 5 times in 50 s, each a gap in the sound. Letting the
    // raise go sooner after a lone stall may cost one more, at the first stall that repeats it,
    // and no more than that.
    let mut failures = Vec::new();
    for (name, sound) in [
        ("music", stereo_music(60.0, 5)),
        ("notes", stereo_notes(60.0, 5)),
    ] {
        for every_s in [3.0, 8.0, 15.0] {
            let stalls = every(5_000.0, every_s * 1_000.0, 55_000.0);
            let arrivals = arrivals(&sound.sent, &stalls, STALL_MS, quiet_path(), 7);
            let now = summary(
                &play_share(&arrivals, 60.0, PlayoutConfig::stream_audio()),
                4_000.0,
            );
            let before = summary(
                &play_share(&arrivals, 60.0, with_every_raise_kept_10_s()),
                4_000.0,
            );
            println!(
                "{name}, a stall every {every_s} s ({} stalls): {} underruns, {} with every raise kept 10 s; {now:?}",
                stalls.len(),
                now.underruns,
                before.underruns
            );
            if now.underruns > before.underruns + 1 {
                failures.push(format!(
                    "{name}, every {every_s} s: {} underruns against {}",
                    now.underruns, before.underruns
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_voices_settings_are_every_one_as_before_its_raise_kept_10_s_after_a_lone_dry_spell_too_and_its_burst_in_the_percentile()
 {
    // A voice's settings are its own: what a share's sound changes leaves every one of them as
    // it was.
    assert_eq!(
        PlayoutConfig::default(),
        PlayoutConfig {
            initial_target_ms: 40,
            min_target_ms: 20,
            max_target_ms: 400,
            jitter_window_ms: 10_000,
            jitter_percentile: 0.97,
            raise_target_on_underrun: true,
            underrun_hold_ms: 10_000,
            lone_underrun_hold_ms: 10_000,
            lone_underrun_within_ms: 20_000,
            burst_with_underrun: false,
            min_target_with_loss_ms: 40,
            drop_above_target_ms: 60,
            drop_after_ms: 2_000,
            drop_interval_ms: 1_000,
            time_stretch: true,
            accelerate_above_target_ms: 10,
            accelerate_after_ms: 200,
            accelerate_rate: 0.15,
            accelerate_max_rate: 1.0,
            accelerate_max_rate_above_ms: 500,
            expand_below_target_ms: 2,
            expand_rate: 0.15,
            stretch_min_correlation: 0.9,
            stretch_low_energy_dbfs: -45.0,
            stretch_from_pull_start: true,
            catch_up_above_target_ms: 1_000,
            silence_threshold_dbfs: -55.0,
            conceal_fade_after_ms: 100,
            restart_jump_ms: 3_000,
            rebase_on_underruns: true,
            hold_expand_rate: 0.25,
            hold_unclean_after_ms: 200,
        }
    );
}
