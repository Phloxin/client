// What the chain costs per 10 ms block on this machine: the whole chain (echo cancellation,
// noise suppression, gain control, the gate) and each stage on its own, over 60 s of generated
// far end, near end and noise, five runs each, one thread. Prints mean, 99th percentile and worst
// block (after the first second) in microseconds. No devices.
//
//   cargo run --release -p pylon-voice-capture --example cost

use std::time::{Duration, Instant};

use pylon_voice_capture::{BLOCK, MicChain, Settings};

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

/// Bursts of harmonics on a moving pitch, 4 syllables a second, with pauses.
fn talker(seconds: usize, f0: f64, seed: u64) -> Vec<f32> {
    let mut rng = Rng(seed);
    let n = seconds * 48_000;
    let mut phase = 0.0f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / 48_000.0;
            let env = ((t * 4.0 * std::f64::consts::PI).sin().max(0.0))
                * if (t as usize) % 5 == 4 { 0.0 } else { 1.0 };
            phase += f0 * (1.0 + 0.1 * (t * 1.3).sin()) / 48_000.0;
            let h: f64 = (1..12)
                .map(|k| (2.0 * std::f64::consts::PI * phase * k as f64).sin() / k as f64)
                .sum();
            (0.05 * env * h + 0.001 * rng.next()) as f32
        })
        .collect()
}

fn main() {
    let seconds = 60;
    let far = talker(seconds, 110.0, 1);
    let near = talker(seconds, 190.0, 2);
    // The echo: the far end 60 ms later at a third of its level, under the near talker.
    let mic: Vec<f32> = (0..far.len())
        .map(|i| near[i] * 0.5 + if i >= 2880 { far[i - 2880] * 0.3 } else { 0.0 })
        .collect();
    let all = Settings {
        echo_cancellation: true,
        noise_suppression: true,
        gain_control: true,
        gate: true,
        ..Settings::default()
    };
    let configs: [(&str, Settings); 5] = [
        ("whole chain", all),
        (
            "echo cancellation",
            Settings {
                echo_cancellation: true,
                noise_suppression: false,
                ..Settings::default()
            },
        ),
        ("noise suppression (default)", Settings::default()),
        (
            "gain control",
            Settings {
                gain_control: true,
                noise_suppression: false,
                ..Settings::default()
            },
        ),
        (
            "gate and levels only",
            Settings {
                gate: true,
                noise_suppression: false,
                ..Settings::default()
            },
        ),
    ];
    println!("| configuration | mean µs | p99 µs | worst µs (after 1 s) | construct µs |");
    println!("|---|---:|---:|---:|---:|");
    for (name, settings) in configs {
        let mut times = Vec::new();
        let mut worst = 0u128;
        let mut construct = 0.0;
        for _run in 0..5 {
            let t = Instant::now();
            let mut chain = MicChain::new(settings);
            construct = t.elapsed().as_secs_f64() * 1e6;
            let base = Instant::now();
            let mut reference = [0.0f32; BLOCK];
            let mut block = [0.0f32; BLOCK];
            for b in 0..far.len() / BLOCK {
                let r = b * BLOCK..(b + 1) * BLOCK;
                reference.copy_from_slice(&far[r.clone()]);
                block.copy_from_slice(&mic[r]);
                let capture = base + Duration::from_millis(10 * b as u64);
                let t = Instant::now();
                chain.push_reference(&reference, capture + Duration::from_millis(60));
                std::hint::black_box(chain.process(&mut block, capture));
                let ns = t.elapsed().as_nanos();
                times.push(ns);
                if b >= 100 {
                    worst = worst.max(ns);
                }
            }
        }
        let mean = times.iter().sum::<u128>() as f64 / times.len() as f64 / 1000.0;
        times.sort_unstable();
        let p99 = times[times.len() * 99 / 100] as f64 / 1000.0;
        println!(
            "| {name} | {mean:.1} | {p99:.1} | {:.0} | {construct:.0} |",
            worst as f64 / 1000.0
        );
    }
}
