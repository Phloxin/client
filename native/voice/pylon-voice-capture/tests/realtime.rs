// The chain runs next to the audio path: once made, it must not allocate (nor free). A counting
// allocator watches every reference pushed and every block processed through a call with echo,
// noise and a voice, while every stage is switched on and off, the gain and the threshold move,
// the reference comes early, late, in bursts that overflow its queue, and not at all, and NaN
// and infinite samples come in from the microphone and the reference.
//
// What this shows holds for a chain whose stages all ran from its first block, once warm: a stage
// first switched on mid-call makes its libraries' one-time allocations then, on the audio thread
// (measured below).

mod common;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    time::{Duration, Instant},
};

use common::*;
use pylon_voice_capture::{BLOCK, MicChain, Settings};

struct Counting;

thread_local! {
    static WATCHING: Cell<bool> = const { Cell::new(false) };
    // Counted per thread: the tests run side by side, and each watches only its own work.
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn note() {
    if WATCHING.with(Cell::get) {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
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
    let before = ALLOCATIONS.with(Cell::get);
    WATCHING.with(|w| w.set(true));
    let result = f();
    WATCHING.with(|w| w.set(false));
    (result, ALLOCATIONS.with(Cell::get) - before)
}

/// Blocks before the count starts. Two things are made or freed once, on early blocks, by the
/// libraries: the FFT plans RNNoise caches per thread (`easyfft`), on the first block a thread
/// runs, and AEC3's initial comfort-noise estimate, freed after its first 4 s of audio (1000 of
/// its 4 ms blocks), as WebRTC does.
const WARM_UP: usize = 500;

#[test]
fn a_warm_chain_whose_stages_ran_from_the_start_never_allocates_processing_pushing_switching_or_restarting_its_alignment()
 {
    let sc = scene(&EchoPath::default(), 20.0, 10.0, 10.0);
    let mut mic = sc.mic.clone();
    add(&mut mic, &fan(40.0, -50.0, 3));
    let all = Settings {
        echo_cancellation: true,
        noise_suppression: true,
        gain_control: true,
        gate: true,
        ..Settings::default()
    };
    let mut chain = MicChain::new(all);
    let base = Instant::now();
    let blocks = mic.len() / BLOCK;
    let mut reference = [0.0f32; BLOCK];
    let mut block = [0.0f32; BLOCK];
    let mut settings = all;
    let mut total = 0;
    for b in 0..blocks {
        let r = b * BLOCK..(b + 1) * BLOCK;
        let capture = base + Duration::from_millis(10 * b as u64);
        reference.copy_from_slice(&sc.far[r.clone()]);
        block.copy_from_slice(&mic[r]);
        // A driver's NaN and infinities, from time to time.
        if b % 300 == 7 {
            block[11] = f32::NAN;
            block[12] = f32::INFINITY;
            reference[13] = f32::NAN;
        }
        let ((), allocations) = watched(|| {
            match b % 1000 {
                // A stall of the output: no reference for half a second.
                600..=650 => {}
                // A burst far ahead, more than the queue holds.
                700 => {
                    for k in 0..80 {
                        chain.push_reference(
                            &reference,
                            capture + Duration::from_millis(200 + 10 * k),
                        );
                    }
                }
                // Late blocks.
                800..=810 => chain.push_reference(&reference, capture - Duration::from_millis(40)),
                _ => chain.push_reference(&reference, capture + Duration::from_millis(60)),
            }
            if b > WARM_UP && b % 125 == 0 {
                let k = b / 125;
                settings.echo_cancellation = k % 2 == 0;
                settings.noise_suppression = k % 3 != 0;
                settings.gain_control = k % 4 < 2;
                settings.gate = k % 5 != 0;
                settings.gate_threshold = 10.0 + (k % 7) as f32 * 3.0;
                settings.mic_gain_db = (k % 3) as f32 * 3.0;
                settings.profile = if k % 11 == 0 {
                    pylon_voice_capture::Profile::HiFi
                } else {
                    pylon_voice_capture::Profile::Speech
                };
                chain.set_settings(settings);
            }
            // A device change now and then, with the reference queued far ahead.
            if b % 1000 == 705 {
                chain.restart_alignment();
            }
            let _ = chain.process(&mut block, capture);
            let _ = chain.reference_counts();
            let _ = chain.stage_states();
            let _ = chain.counts();
        });
        if b >= WARM_UP {
            total += allocations;
        }
    }
    let counts = chain.reference_counts();
    assert!(
        counts.dropped_full > 0
            && counts.late > 0
            && counts.discarded > 0
            && counts.starved > 0
            && counts.restarts > 0,
        "{counts:?}"
    );
    let cleaned = chain.counts();
    assert!(
        cleaned.input_non_finite > 0 && cleaned.reference_non_finite > 0,
        "{cleaned:?}"
    );
    assert_eq!(total, 0, "allocations after the first {WARM_UP} blocks");
}

/// What a stage allocates (and frees) when it is first switched on mid-call, in a chain made with
/// every stage off and run warm: each stage in turn, 6 s apart, counted per block.
#[test]
fn a_stage_first_switched_on_mid_call_allocates_only_its_libraries_one_time_state() {
    let sc = scene(&EchoPath::default(), 20.0, 0.0, 0.0);
    let mut chain = MicChain::new(Settings {
        noise_suppression: false,
        ..Settings::default()
    });
    let base = Instant::now();
    let mut settings = chain.settings();
    let mut block = [0.0f32; BLOCK];
    let mut reference = [0.0f32; BLOCK];
    type Change<'a> = (&'a str, &'a dyn Fn(&mut Settings));
    let stages: [Change; 3] = [
        ("echo cancellation", &|s| s.echo_cancellation = true),
        ("noise suppression", &|s| s.noise_suppression = true),
        ("gain control", &|s| s.gain_control = true),
    ];
    let mut b = 0usize;
    let mut step = |chain: &mut MicChain, b: &mut usize| -> usize {
        let i = *b % (sc.mic.len() / BLOCK);
        let r = i * BLOCK..(i + 1) * BLOCK;
        let capture = base + Duration::from_millis(10 * *b as u64);
        reference.copy_from_slice(&sc.far[r.clone()]);
        block.copy_from_slice(&sc.mic[r]);
        *b += 1;
        watched(|| {
            chain.push_reference(&reference, capture + Duration::from_millis(60));
            let _ = chain.process(&mut block, capture);
        })
        .1
    };
    for _ in 0..WARM_UP {
        step(&mut chain, &mut b);
    }
    let mut report = Vec::new();
    for (name, switch_on) in stages {
        switch_on(&mut settings);
        let switched = watched(|| chain.set_settings(settings)).1;
        let mut blocks = Vec::new();
        let mut total = switched;
        for k in 0..600 {
            let n = step(&mut chain, &mut b);
            if n > 0 {
                blocks.push((k, n));
                total += n;
            }
        }
        eprintln!(
            "{name}: {total} allocations and frees ({switched} in the switch itself), by block after it: {blocks:?}"
        );
        report.push((name, total, blocks));
    }
    // Once each stage has run its first 6 s, the chain is as warm as one made with it on.
    for _ in 0..300 {
        assert_eq!(step(&mut chain, &mut b), 0, "after the first runs");
    }
    // Every one-time allocation happens on the first block a stage runs, but AEC3's release of its
    // initial comfort-noise estimate after 4 s of its audio.
    for (name, _, blocks) in &report {
        assert!(
            blocks
                .iter()
                .all(|&(k, _)| k == 0 || (395..=405).contains(&k)),
            "{name}: {blocks:?}"
        );
    }
}
