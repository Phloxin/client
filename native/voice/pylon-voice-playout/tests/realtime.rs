// The pull path runs on the device's real-time thread: once the streams are set up it must not
// allocate (nor free). A counting allocator watches every pull and every insert through a call
// that loses, reorders, duplicates and delays packets, falls silent, stalls, drops and inserts
// frames, takes pitch periods out and repeats them, jumps to the target, starts its window afresh
// after a lasting latency step, stops pulling for a while, starts over, changes gains and mutes,
// and adds and removes streams.

mod common;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use common::*;
use pylon_voice_playout::{Mixer, PlayoutConfig, PlayoutStream};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

fn note() {
    if WATCHING.with(Cell::get) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

// SAFETY: every call goes on to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note();
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn watched<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    WATCHING.with(|w| w.set(true));
    let result = f();
    WATCHING.with(|w| w.set(false));
    (result, ALLOCATIONS.load(Ordering::Relaxed) - before)
}

#[test]
fn pulling_and_inserting_never_allocate_once_the_streams_exist() {
    let seconds = 40.0;
    // 0: talk with DTX over a jittery, lossy, duplicating path.
    let (talk, _) = encode_talk(seconds, true, 1);
    let mut path = Path::new(
        Network {
            base_ms: 20.0,
            jitter: Jitter::Spiky {
                sd_ms: 30.0,
                spike_ms: 250.0,
                mean_interval_s: 8.0,
            },
            loss: Loss::Bursty {
                loss: 0.05,
                mean_burst: 3.0,
            },
            duplicate: 0.02,
        },
        3,
    );
    let mut feeds: Vec<Vec<(f64, Sent)>> = vec![Vec::new(); 7];
    let mut times = Vec::new();
    for packet in &talk {
        path.carry(sent_ms(packet.frame), &mut times);
        feeds[0].extend(times.iter().map(|t| (*t, packet.clone())));
    }
    // 1: a voice that never pauses, stalled for 400 ms at 5 s: waits, fades, drops.
    let (voice, _) = encode_pcm(&continuous_voice(seconds), false);
    feeds[1] = voice
        .iter()
        .map(|p| {
            let t = sent_ms(p.frame);
            let t = if (5_000.0..5_400.0).contains(&t) {
                5_400.0
            } else {
                t
            };
            (t + 20.0, p.clone())
        })
        .collect();
    // 2: talk that starts over at 15 s with a stray far-ahead packet before.
    let (first, _) = encode_talk(seconds, false, 2);
    for packet in &first {
        let mut packet = packet.clone();
        let t = sent_ms(packet.frame) + 20.0;
        if t > 15_000.0 {
            packet.seq += 30_000;
            packet.timestamp = packet.timestamp.wrapping_add(777_777);
        }
        if packet.frame == 400 {
            let mut stray = packet.clone();
            stray.seq += 9_000;
            feeds[2].push((t + 1.0, stray));
        }
        feeds[2].push((t, packet));
    }
    // What the network held back arrives at once at the end: `stall` from `at` ms.
    let held = |sent: &[Sent], at: f64, stall: f64| -> Vec<(f64, Sent)> {
        sent.iter()
            .map(|p| {
                let t = sent_ms(p.frame) + 20.0;
                let t = if (at..at + stall).contains(&t) {
                    at + stall
                } else {
                    t
                };
                (t, p.clone())
            })
            .collect()
    };
    // 3: a buzz the network holds for 2.5 s at 8 s: a jump to the target, then accelerate.
    let (buzz, _) = encode_pcm(&continuous_voice(seconds), false);
    feeds[3] = held(&buzz, 8_000.0, 2_500.0);
    // 4: music held for 800 ms at 6 s: accelerate where it finds a period, drops where not.
    let (tune, _) = encode_pcm(&music(seconds, 4), false);
    feeds[4] = held(&tune, 6_000.0, 800.0);
    // 5: a tone over a jittery path with a loss at 5 s: the floor rises, expand lifts the delay.
    let (tone, _) = encode_pcm(&steady_tone(440.0, seconds), false);
    let mut jittery = Path::new(
        Network {
            jitter: Jitter::HalfNormal { sigma_ms: 5.0 },
            ..Network::clean()
        },
        9,
    );
    for packet in tone.iter().filter(|p| p.frame != 250) {
        jittery.carry(sent_ms(packet.frame), &mut times);
        feeds[5].extend(times.iter().map(|t| (*t, packet.clone())));
    }
    // 6: a voice whose path's latency steps from 20 ms to 1.1 s at 9 s and stays there: the
    // window's base goes stale and starts afresh.
    let (stepped, _) = encode_pcm(&continuous_voice(seconds), false);
    feeds[6] = stepped
        .iter()
        .map(|p| {
            let t = sent_ms(p.frame);
            (t + if t >= 9_000.0 { 1_100.0 } else { 20.0 }, p.clone())
        })
        .collect();
    for feed in &mut feeds {
        feed.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    // The stream ids of the feeds: 3 is added and removed as the call goes on.
    let ids = [0u64, 1, 2, 10, 11, 12, 13];

    let mut mixer = Mixer::with_capacity(8);
    for id in ids {
        mixer
            .add(id, PlayoutStream::new(PlayoutConfig::default()).unwrap())
            .ok()
            .unwrap();
    }
    let start = Instant::now();
    let mut next = [0usize; 7];
    let pull = 441;
    let mut out = vec![0f32; pull * 2];
    let (mut pull_allocations, mut insert_allocations) = (0, 0);
    let mut pulled = 0u64;
    let mut step = 0;
    // The output is away for 1 s at 20 s: nothing is pulled, and what arrives meanwhile is
    // dropped. The receiver stalls at 30 s: nothing is pulled for 1.3 s, and what arrived
    // meanwhile is read at its end. Each pull plays 20 ms after it (the output's latency).
    let away_ns = 1_000_000_000u64;
    let mut away_done = false;
    let gap_ns = 1_300_000_000u64;
    while (pulled as f64) < seconds * RATE as f64 {
        let pulled_ns = pulled * 1_000_000_000 / RATE as u64;
        let mut now_ns = pulled_ns;
        if pulled_ns >= 20_000_000_000 {
            now_ns += away_ns;
            if !away_done {
                away_done = true;
                for (feed, next) in next.iter_mut().enumerate() {
                    while feeds[feed]
                        .get(*next)
                        .is_some_and(|(arrival, _)| *arrival <= now_ns as f64 / 1e6)
                    {
                        *next += 1;
                    }
                }
            }
        }
        if pulled_ns + away_ns >= 30_000_000_000 {
            now_ns += gap_ns;
        }
        for (feed, &id) in ids.iter().enumerate() {
            while let Some((arrival, packet)) = feeds[feed].get(next[feed]) {
                if *arrival > now_ns as f64 / 1e6 {
                    break;
                }
                let at = start + Duration::from_nanos((arrival * 1e6) as u64);
                if let Some(stream) = mixer.stream_mut(id) {
                    insert_allocations += watched(|| stream.insert(packet.packet(), at)).1;
                }
                next[feed] += 1;
            }
        }
        // Set-up changes between pulls, as a control thread would make them.
        match step {
            300 => {
                mixer.set_gain(0, 1.7);
            }
            500 => {
                mixer.set_muted(1, true);
            }
            700 => {
                mixer.set_muted(1, false);
                mixer.set_master_gain(0.6);
            }
            900 => {
                mixer
                    .add(3, PlayoutStream::new(PlayoutConfig::default()).unwrap())
                    .ok()
                    .unwrap();
            }
            1200 => {
                mixer.remove(3);
            }
            _ => {}
        }
        let now = start + Duration::from_nanos(now_ns);
        let play = now + Duration::from_millis(20);
        pull_allocations += watched(|| mixer.pull(&mut out, play, now)).1;
        if step == 1300 {
            // The removed stream is freed here, outside the pull.
            assert!(mixer.take_removed().is_some());
        }
        pulled += pull as u64;
        step += 1;
    }
    assert_eq!(pull_allocations, 0);
    assert_eq!(insert_allocations, 0);

    // The call went through what it was meant to.
    let talk = mixer.stream(0).unwrap().stats();
    let voice = mixer.stream(1).unwrap().stats();
    let restarted = mixer.stream(2).unwrap().stats();
    let jumped = mixer.stream(10).unwrap().stats();
    let tune = mixer.stream(11).unwrap().stats();
    let tone = mixer.stream(12).unwrap().stats();
    let stepped = mixer.stream(13).unwrap().stats();
    println!("{talk:?}\n{voice:?}\n{restarted:?}\n{jumped:?}\n{tune:?}\n{tone:?}\n{stepped:?}");
    assert!(talk.lost > 0 && talk.fec_recovered > 0 && talk.late_dropped > 0);
    assert!(talk.duplicates > 0 && talk.comfort_ms > 0.0);
    assert!(voice.frames_inserted > 0 && voice.periods_removed > 0);
    assert_eq!(restarted.restarts, 1);
    assert!(restarted.discarded >= 1);
    assert!(jumped.catch_ups >= 1 && jumped.periods_removed > 0);
    assert!(tune.frames_dropped > 0 && tune.stretch_refused > 0);
    assert!(tone.periods_repeated > 0);
    assert!(stepped.rebases >= 1, "{stepped:?}");
    for stats in [talk, voice, restarted, jumped, tune, tone, stepped] {
        assert_eq!(stats.pull_gaps, 2);
    }
    assert!(talk.gap_packets + voice.gap_packets > 0);
    // The frames whose play time passed while the output was away were skipped, not concealed
    // one by one: about 1 s of them, of the voice that never pauses.
    assert!(voice.lost >= 40, "{voice:?}");
}
