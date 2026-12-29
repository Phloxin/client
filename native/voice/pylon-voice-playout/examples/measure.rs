// The playout measured over simulated calls: delay (in the buffer, and from the sender to the
// ear), concealment, FEC, adaptation and quality against the clean decode for a set of network,
// sender and receiver profiles and sources (speech with pauses, speech without, a buzz, a steady
// tone, music), with the old delay rules (no time-scaling, no loss floor, no catch-up) beside the
// new; then the same calls through the `neteq` crate (a Rust port of WebRTC's NetEQ) for
// comparison; then the CPU cost of decoding, buffering and mixing, the worst pull, and what a pull
// allocates. Everything is seeded; a run prints the same tables (but the CPU figures).
//
//   cargo run --release -p pylon-voice-playout --example measure            (all, a few minutes)
//   cargo run --release -p pylon-voice-playout --example measure -- --quick (30 s calls, 5 min skew)
//   ... -- --cpu      (the CPU figures only)
//   ... -- --only tone (only the profiles whose name holds "tone")
//   ... -- --sender-stall (only a share's sound through sender stalls, for each candidate of
//                          the share sound's settings; nothing else)

#[path = "../tests/common/mod.rs"]
mod common;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use common::*;
use pylon_voice_playout::{
    FrameEvent, FrameKind, Mixer, PlayoutConfig, PlayoutStats, PlayoutStream,
};

// ---- Counting what a pull allocates ------------------------------------------------------------

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static FREES: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static WATCHING: Cell<bool> = const { Cell::new(false) };
}

// SAFETY: every call goes on to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if WATCHING.with(Cell::get) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if WATCHING.with(Cell::get) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if WATCHING.with(Cell::get) {
            FREES.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if WATCHING.with(Cell::get) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Runs `f` counting the allocations and frees made on this thread.
fn watched<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    let (a, b) = (
        ALLOCATIONS.load(Ordering::Relaxed),
        FREES.load(Ordering::Relaxed),
    );
    WATCHING.with(|w| w.set(true));
    let result = f();
    WATCHING.with(|w| w.set(false));
    (
        result,
        ALLOCATIONS.load(Ordering::Relaxed) - a,
        FREES.load(Ordering::Relaxed) - b,
    )
}

// ---- The neteq crate behind the harness's calls ------------------------------------------------

/// The `neteq` crate as a `Playout`. Its interface is WebRTC's: 10 ms of 16 bit audio per
/// `get_audio`, packets timed by those calls (its tick timer), not by their arrival times. Its
/// decoder is ropus, a fixed-point port of libopus; a mono sender decodes to mono, copied to both
/// channels here. The timestamp of what it plays is read from its sync buffer (its
/// frame's own timestamp never moves back, so it stands still while late audio plays out after a
/// long concealment); the delay is computed here as for the stream (play time less RTP time less the least transit of the last
/// 10 s), and two decoded 10 ms blocks that make one 20 ms frame are reported as one, so the
/// harness's frame comparisons apply to it.
struct NetEqPlayout {
    neteq: neteq::NetEq,
    frame: neteq::AudioFrame,
    epoch: Option<Instant>,
    transits: VecDeque<(i64, i64)>,
    events: VecDeque<FrameEvent>,
    held: Option<FrameEvent>,
    position: u64,
    last: neteq::NetEqLifetimeStatistics,
    /// The timestamp after the last block of decoded audio.
    played_to: Option<i64>,
}

const OPUS_PAYLOAD_TYPE: u8 = 111;

fn unwrap_ts(timestamp: u32) -> i64 {
    FIRST_TS as i64 + i64::from(timestamp.wrapping_sub(FIRST_TS))
}

fn ts_us(ts: i64) -> i64 {
    ts * 1_000_000 / RATE as i64
}

impl NetEqPlayout {
    fn new() -> Self {
        let mut neteq = neteq::NetEq::builder(neteq::Config::default())
            .clock(Arc::new(neteq::api::SimulatedClock::new(0)))
            .build();
        // WebRTC's SDP for Opus: two channels on the line; without `stereo=1` a mono decoder.
        assert!(neteq.register_payload_type(
            i32::from(OPUS_PAYLOAD_TYPE),
            &neteq::SdpAudioFormat::new("opus", 48_000, 2),
        ));
        NetEqPlayout {
            neteq,
            frame: neteq::AudioFrame::new(),
            epoch: None,
            transits: VecDeque::new(),
            events: VecDeque::new(),
            held: None,
            position: 0,
            last: neteq::NetEqLifetimeStatistics::default(),
            played_to: None,
        }
    }

    fn time_us(&mut self, at: Instant) -> i64 {
        let epoch = *self.epoch.get_or_insert(at);
        match at.checked_duration_since(epoch) {
            Some(after) => after.as_micros() as i64,
            None => -(epoch.duration_since(at).as_micros() as i64),
        }
    }

    fn emit(&mut self, event: FrameEvent) {
        if let Some(held) = self.held.take() {
            if event.kind == FrameKind::Decoded
                && event.timestamp == held.timestamp.map(|ts| ts + 480)
            {
                self.events.push_back(FrameEvent {
                    samples: 960,
                    ..held
                });
                return;
            }
            self.events.push_back(held);
        }
        let aligned = event
            .timestamp
            .is_some_and(|ts| (ts - FIRST_TS as i64).rem_euclid(FRAME as i64) == 0);
        if event.kind == FrameKind::Decoded && aligned {
            self.held = Some(event);
        } else {
            self.events.push_back(event);
        }
    }
}

impl Playout for NetEqPlayout {
    fn insert(&mut self, sent: &Sent, arrival: Instant) {
        let now = self.time_us(arrival);
        let header = neteq::RtpHeader {
            marker_bit: sent.marker,
            payload_type: OPUS_PAYLOAD_TYPE,
            sequence_number: sent.seq as u16,
            timestamp: sent.timestamp,
            ssrc: 1,
        };
        let _ = self.neteq.insert_packet(
            &header,
            &sent.payload,
            neteq::RtpPacketInfo::new(&header, Some(now)),
        );
        let ts = unwrap_ts(sent.timestamp);
        self.transits.push_back((now, now - ts_us(ts)));
        while self
            .transits
            .front()
            .is_some_and(|(at, _)| *at < now - 10_000_000)
        {
            self.transits.pop_front();
        }
    }

    fn pull(&mut self, out: &mut [f32], play: Instant, _now: Instant) {
        assert_eq!(out.len(), 480 * 2, "neteq makes 10 ms at a time");
        let at = self.time_us(play);
        let ok = self.neteq.get_audio(&mut self.frame, None).is_ok();
        let channels = self.frame.num_channels.max(1);
        let samples = self.frame.samples_per_channel;
        let data = self.frame.data();
        for i in 0..480 {
            let (l, r) = if ok && i < samples {
                let l = data[i * channels] as f32 / 32768.0;
                let r = if channels > 1 {
                    data[i * channels + 1] as f32 / 32768.0
                } else {
                    l
                };
                (l, r)
            } else {
                (0.0, 0.0)
            };
            out[2 * i] = l;
            out[2 * i + 1] = r;
        }
        let stats = self.neteq.lifetime_statistics();
        let kind = if !ok || self.frame.muted() || samples == 0 {
            FrameKind::Silence
        } else if stats.removed_samples_for_acceleration
            > self.last.removed_samples_for_acceleration
        {
            FrameKind::Accelerated
        } else if stats.inserted_samples_for_deceleration
            > self.last.inserted_samples_for_deceleration
        {
            FrameKind::Expanded
        } else if stats.concealed_samples > self.last.concealed_samples {
            FrameKind::Concealed
        } else if matches!(
            self.frame.speech_type,
            neteq::OutputSpeechType::Cng | neteq::OutputSpeechType::PlcCng
        ) {
            FrameKind::Comfort
        } else {
            FrameKind::Decoded
        };
        self.last = stats;
        // The sync buffer: what follows the block just played is its end less what is still to
        // play. The block starts where the one before it ended (an accelerated block took more
        // than 10 ms of the timeline), or 10 ms before its end.
        let sync = self.neteq.sync_buffer_for_test();
        let after = unwrap_ts(
            sync.end_timestamp()
                .wrapping_sub(sync.future_length() as u32),
        );
        let audio = matches!(
            kind,
            FrameKind::Decoded | FrameKind::Accelerated | FrameKind::Expanded
        );
        let timestamp = audio.then(|| match self.played_to {
            Some(before) if after > before && after - before <= 4 * 480 => before,
            _ => after - 480,
        });
        self.played_to = audio.then_some(after);
        let base = self.transits.iter().map(|(_, t)| *t).min();
        let delay_ms = timestamp
            .zip(base)
            .map(|(ts, base)| (at - ts_us(ts) - base) as f32 / 1000.0);
        let event = FrameEvent {
            position: self.position,
            samples: 480,
            kind,
            timestamp,
            delay_ms,
            spliced: 0,
        };
        self.position += 480;
        self.emit(event);
    }

    fn next_event(&mut self) -> Option<FrameEvent> {
        self.events.pop_front()
    }

    fn stats(&self) -> PlayoutStats {
        let s = self.neteq.lifetime_statistics();
        let ms = |samples: u64| samples as f64 / 48.0;
        PlayoutStats {
            packets_received: s.jitter_buffer_packets_received,
            concealed_ms: ms(s.concealed_samples),
            discarded: s.packets_discarded,
            current_delay_ms: self.neteq.filtered_current_delay_ms() as f32,
            target_delay_ms: self.neteq.target_delay_ms() as f32,
            accelerated_ms: ms(s.removed_samples_for_acceleration),
            expanded_ms: ms(s.inserted_samples_for_deceleration),
            comfort_ms: ms(s.generated_noise_samples),
            ..PlayoutStats::default()
        }
    }
}

// ---- Profiles ----------------------------------------------------------------------------------

/// The delay rules before time-scaling: no accelerate or expand, no loss floor, no catch-up.
fn old_rules() -> PlayoutConfig {
    PlayoutConfig {
        time_stretch: false,
        min_target_with_loss_ms: 0,
        catch_up_above_target_ms: 1_000_000,
        ..PlayoutConfig::default()
    }
}

fn source_name(source: Source) -> &'static str {
    match source {
        Source::Speech => "speech",
        Source::ContinuousSpeech => "continuous speech",
        Source::Buzz => "continuous voice (buzz)",
        Source::Tone { .. } => "steady tone 440 Hz",
        Source::Music => "music",
    }
}

const CONTINUOUS: [Source; 4] = [
    Source::ContinuousSpeech,
    Source::Buzz,
    Source::Tone { hz: 440.0 },
    Source::Music,
];

fn profiles(quick: bool) -> Vec<Scenario> {
    let five_min = if quick { 30.0 } else { 300.0 };
    let hour = if quick { 300.0 } else { 3600.0 };
    let clean = Network::clean();
    let mut list = Vec::new();
    let mut push = |name: &str, network: Network, seconds: f64, ppm: f64| {
        for dtx in [true, false] {
            list.push(Scenario {
                sender_ppm: ppm,
                ..Scenario::talk(name, network, seconds, dtx)
            });
        }
    };
    push("clean (2 ms)", clean, five_min, 0.0);
    push(
        "5 % random loss",
        Network {
            loss: Loss::Random(0.05),
            ..clean
        },
        five_min,
        0.0,
    );
    push(
        "5 % bursty loss (GE, burst 3)",
        Network {
            loss: Loss::Bursty {
                loss: 0.05,
                mean_burst: 3.0,
            },
            ..clean
        },
        five_min,
        0.0,
    );
    push(
        "30 ms jitter (lognormal)",
        Network {
            jitter: Jitter::LogNormal { sd_ms: 30.0 },
            ..clean
        },
        five_min,
        0.0,
    );
    push(
        "80 ms jitter + 250 ms spikes",
        Network {
            jitter: Jitter::Spiky {
                sd_ms: 80.0,
                spike_ms: 250.0,
                mean_interval_s: 20.0,
            },
            ..clean
        },
        five_min,
        0.0,
    );
    push("sender +300 ppm", clean, hour, 300.0);
    push("sender -300 ppm", clean, hour, -300.0);
    // A route change: every packet 60 ms later from a third of the call to two thirds. A busy
    // sender: packets leave up to 3 ms either side of when they are due, and the sender stalls
    // for 40 ms every 10 s on average.
    let route = RouteChange {
        from_ms: five_min * 1000.0 / 3.0,
        to_ms: five_min * 1000.0 * 2.0 / 3.0,
        extra_ms: 60.0,
    };
    let busy = SenderTiming {
        jitter_ms: 3.0,
        stall_ms: 40.0,
        stall_mean_interval_s: 10.0,
    };
    for (name, route_change, sender_timing) in [
        ("route change +60 ms (1/3 to 2/3)", Some(route), None),
        ("busy sender (±3 ms, 40 ms stalls)", None, Some(busy)),
    ] {
        for dtx in [true, false] {
            list.push(Scenario {
                route_change,
                sender_timing,
                ..Scenario::talk(name, clean, five_min, dtx)
            });
        }
    }
    // Sources that never pause (no DTX): nothing but time-scaling and drops moves their delay.
    for source in CONTINUOUS {
        for (what, seconds, ppm, network) in [
            ("clean", five_min, 0.0, clean),
            ("sender +300 ppm", hour, 300.0, clean),
            ("sender -300 ppm", hour, -300.0, clean),
            (
                "5 % random loss",
                five_min,
                0.0,
                Network {
                    loss: Loss::Random(0.05),
                    ..clean
                },
            ),
        ] {
            list.push(Scenario {
                source,
                sender_ppm: ppm,
                ..Scenario::talk(
                    &format!("{}, {what}", source_name(source)),
                    network,
                    seconds,
                    false,
                )
            });
        }
    }
    list.extend(stall_profiles());
    list
}

/// The receiving process stalls for 1.3 s at 20 s: nothing is pulled meanwhile, and everything
/// that came is read at once when it goes on. Beside it, the network holding the packets for
/// 1.3 s while the device goes on pulling: lateness of the same size that is the network's.
/// One minute calls.
fn stall_profiles() -> Vec<Scenario> {
    let mut list = Vec::new();
    for (source, dtx, receiver, seconds) in [
        (Source::Speech, true, true, 1.3),
        (Source::Speech, false, true, 1.3),
        (Source::ContinuousSpeech, false, true, 1.3),
        (Source::Buzz, false, true, 1.3),
        (Source::Tone { hz: 440.0 }, false, true, 1.3),
        (Source::Music, false, true, 1.3),
        // Under the second over the target that is jumped: accelerate takes it out.
        (Source::ContinuousSpeech, false, true, 0.8),
        (Source::Music, false, true, 0.8),
        (Source::Speech, true, false, 1.3),
        (Source::ContinuousSpeech, false, false, 1.3),
        (Source::Music, false, false, 1.3),
    ] {
        let what = if receiver { "receiver" } else { "network" };
        list.push(Scenario {
            source,
            receiver_stall: Some(ReceiverStall {
                at_ms: 20_000.0,
                duration_ms: seconds * 1000.0,
                receiver,
            }),
            ..Scenario::talk(
                &format!("{}, {what} stall {seconds} s", source_name(source)),
                Network::clean(),
                60.0,
                dtx,
            )
        });
    }
    list
}

// ---- Tables ------------------------------------------------------------------------------------

fn is_neteq(variant: &str) -> bool {
    variant.starts_with("neteq")
}

fn na(neteq: bool, value: String) -> String {
    if neteq { "–".to_owned() } else { value }
}

/// Delay is the stream's own, from a packet's arrival to its frame's pull; to the ear is from the
/// frame being complete at the sender to its first sample heard, the device pulling each block
/// `DEVICE_LEAD_MS` before it is heard.
fn table(rows: &[(Scenario, String, Outcome)]) {
    println!(
        "| profile | DTX | variant | mean delay ms | p95 delay ms | max delay ms | mean over target ms | mean to ear ms | p95 to ear ms | max to ear ms | concealed ms/min | lost | FEC recovered | late | drops | inserts (ms) | underruns | silence -/+ ms | accelerated ms (periods) | expanded ms (periods) | refused | catch-ups (ms) | LSD dB | segSNR dB | delay 1st/last min |"
    );
    println!(
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"
    );
    for (scenario, variant, o) in rows {
        let s = o.stats;
        let n = is_neteq(variant);
        println!(
            "| {} | {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.0} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.2} | {:.1} | {:.1}/{:.1} |",
            scenario.name,
            if scenario.dtx { "on" } else { "off" },
            variant,
            o.mean_delay(),
            o.percentile_delay(0.95),
            o.max_delay_ms,
            o.mean_excess(),
            o.mean_ear_delay(),
            o.percentile_ear_delay(0.95),
            o.max_ear_delay(),
            s.concealed_ms / o.minutes,
            na(n, s.lost.to_string()),
            na(n, s.fec_recovered.to_string()),
            na(n, s.late_dropped.to_string()),
            na(n, s.frames_dropped.to_string()),
            na(n, format!("{} ({:.0})", s.frames_inserted, s.inserted_ms)),
            na(n, s.underruns.to_string()),
            na(
                n,
                format!("{:.0}/{:.0}", s.silence_removed_ms, s.silence_added_ms)
            ),
            if n {
                format!("{:.0}", s.accelerated_ms)
            } else {
                format!("{:.0} ({})", s.accelerated_ms, s.periods_removed)
            },
            if n {
                format!("{:.0}", s.expanded_ms)
            } else {
                format!("{:.0} ({})", s.expanded_ms, s.periods_repeated)
            },
            na(n, s.stretch_refused.to_string()),
            na(n, format!("{} ({:.0})", s.catch_ups, s.caught_up_ms)),
            o.quality.lsd_db,
            o.quality.seg_snr_db,
            o.first_minute_delay_ms,
            o.last_minute_delay_ms,
        );
    }
}

/// The aligned comparison (see `Aligned`): mean least log spectral distance of 20 ms of output
/// to the clean decode within ±10 ms, for unscaled, accelerated and expanded frames.
fn quality_table(rows: &[(Scenario, String, Outcome)]) {
    println!(
        "| profile | DTX | variant | aligned LSD unscaled dB (frames) | accelerated dB (frames) | expanded dB (frames) |"
    );
    println!("|---|---|---|---|---|---|");
    let cell = |db: f64, n: u64| {
        if n == 0 {
            "–".to_owned()
        } else {
            format!("{db:.2} ({n})")
        }
    };
    for (scenario, variant, o) in rows {
        let a = o.aligned;
        if a.accelerated_frames + a.expanded_frames == 0 {
            continue;
        }
        println!(
            "| {} | {} | {} | {} | {} | {} |",
            scenario.name,
            if scenario.dtx { "on" } else { "off" },
            variant,
            cell(a.unscaled_db, a.unscaled_frames),
            cell(a.accelerated_db, a.accelerated_frames),
            cell(a.expanded_db, a.expanded_frames),
        );
    }
}

fn recovery_table(rows: &[(Scenario, String, Outcome)]) {
    println!(
        "| profile | DTX | variant | delay before ms | peak after ms | to within 20 ms of target | to within 20 ms of before | delay 10 s after | delay 30 s after | target at end ms | concealed ms | accelerated ms | catch-ups (ms) | drops |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    let time = |t: Option<f64>| t.map_or("never".to_owned(), |t| format!("{:.2} s", t / 1000.0));
    for (scenario, variant, o) in rows {
        let Some(r) = o.recovery else { continue };
        let s = o.stats;
        let n = is_neteq(variant);
        println!(
            "| {} | {} | {} | {:.0} | {:.0} | {} | {} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {} | {} |",
            scenario.name,
            if scenario.dtx { "on" } else { "off" },
            variant,
            r.before_ms,
            r.peak_ms,
            time(r.to_target_ms),
            time(r.to_before_ms),
            r.after_10s_ms,
            r.after_30s_ms,
            s.target_delay_ms,
            s.concealed_ms,
            s.accelerated_ms,
            na(n, format!("{} ({:.0})", s.catch_ups, s.caught_up_ms)),
            na(n, s.frames_dropped.to_string()),
        );
    }
}

fn tone_table(rows: &[(Scenario, String, Outcome)]) {
    println!(
        "| profile | variant | windows plain / scaled | mean abs cents plain / scaled | max abs cents plain / scaled | mean sidebands dB plain / scaled | worst sidebands dB plain / scaled |"
    );
    println!("|---|---|---|---|---|---|---|");
    for (scenario, variant, o) in rows {
        let Some(t) = o.tone else { continue };
        let (p, s) = (t.unscaled, t.scaled);
        let worst = |x: ToneStats| {
            if x.windows == 0 {
                "–".to_owned()
            } else {
                format!("{:.1}", x.max_sideband_db)
            }
        };
        println!(
            "| {} | {} | {} / {} | {:.2} / {:.2} | {:.2} / {:.2} | {:.1} / {:.1} | {} / {} |",
            scenario.name,
            variant,
            p.windows,
            s.windows,
            p.mean_abs_cents,
            s.mean_abs_cents,
            p.max_abs_cents,
            s.max_abs_cents,
            p.mean_sideband_db,
            s.mean_sideband_db,
            worst(p),
            worst(s),
        );
    }
}

// ---- Running ------------------------------------------------------------------------------------

#[derive(Clone)]
enum Implementation {
    Stream(PlayoutConfig),
    NetEq,
}

fn run_all(jobs: Vec<(Scenario, String, Implementation)>) -> Vec<(Scenario, String, Outcome)> {
    let clips = speech_clips();
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
    let jobs = std::sync::Mutex::new(jobs.into_iter().enumerate().collect::<VecDeque<_>>());
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let Some((index, (scenario, variant, implementation))) =
                        jobs.lock().unwrap().pop_front()
                    else {
                        break;
                    };
                    let outcome = match implementation {
                        Implementation::Stream(config) => run(&scenario, config, clips.clone()),
                        Implementation::NetEq => {
                            run_with(&scenario, NetEqPlayout::new(), clips.clone())
                        }
                    };
                    done.lock()
                        .unwrap()
                        .push((index, (scenario, variant, outcome)));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, row)| row).collect()
}

fn networks(quick: bool, only: Option<&str>) {
    let started = Instant::now();
    let wanted = |s: &Scenario| only.is_none_or(|only| s.name.contains(only));
    let mut jobs = Vec::new();
    for scenario in profiles(quick).into_iter().filter(wanted) {
        jobs.push((
            scenario.clone(),
            "old rules".to_owned(),
            Implementation::Stream(old_rules()),
        ));
        jobs.push((
            scenario.clone(),
            "new rules".to_owned(),
            Implementation::Stream(PlayoutConfig::default()),
        ));
        jobs.push((scenario, "neteq 1.0.4".to_owned(), Implementation::NetEq));
    }
    let rows = run_all(jobs);
    let ours: Vec<_> = rows
        .iter()
        .filter(|(_, v, _)| !is_neteq(v))
        .cloned()
        .collect();
    let theirs: Vec<_> = rows
        .iter()
        .filter(|(_, v, _)| is_neteq(v))
        .cloned()
        .collect();
    println!("## Profiles: old rules and new\n");
    table(&ours);
    println!("\n## The same calls through the neteq crate\n");
    table(&theirs);
    println!("\n## Receiver stall: recovery\n");
    recovery_table(&rows);
    println!("\n## Time-scaled audio against the clean decode (aligned)\n");
    quality_table(&rows);
    println!("\n## A steady tone's pitch through time-scaling\n");
    tone_table(&rows);

    // The same calls with one rule changed at a time.
    let mut jobs = Vec::new();
    let with = |change: fn(&mut PlayoutConfig)| {
        let mut config = PlayoutConfig::default();
        change(&mut config);
        Implementation::Stream(config)
    };
    for scenario in profiles(quick).into_iter().filter(wanted) {
        let name = scenario.name.as_str();
        if name.contains("loss") || name.starts_with("clean") {
            jobs.push((
                scenario.clone(),
                "no loss floor".to_owned(),
                with(|c| c.min_target_with_loss_ms = 0),
            ));
        }
        if name.contains("jitter") {
            jobs.push((
                scenario.clone(),
                "95th percentile".to_owned(),
                with(|c| c.jitter_percentile = 0.95),
            ));
        }
        if name.contains("spikes") {
            jobs.push((
                scenario.clone(),
                "underrun raise held 2 s".to_owned(),
                with(|c| {
                    c.underrun_hold_ms = 2_000;
                    c.lone_underrun_hold_ms = 2_000;
                }),
            ));
            jobs.push((
                scenario.clone(),
                "3 s window".to_owned(),
                with(|c| c.jitter_window_ms = 3_000),
            ));
            jobs.push((
                scenario.clone(),
                "95th, raise held 2 s".to_owned(),
                with(|c| {
                    c.jitter_percentile = 0.95;
                    c.underrun_hold_ms = 2_000;
                    c.lone_underrun_hold_ms = 2_000;
                }),
            ));
            jobs.push((
                scenario.clone(),
                "no underrun raise".to_owned(),
                with(|c| c.raise_target_on_underrun = false),
            ));
        }
        if !scenario.source.pauses() || name.contains("busy") || name.contains("route") {
            jobs.push((
                scenario.clone(),
                "accelerate above 10 ms".to_owned(),
                with(|c| c.accelerate_above_target_ms = 10),
            ));
        }
        if name.contains("ppm")
            || name.contains("busy")
            || name.contains("jitter")
            || name.contains("route")
            || name.contains("clean")
        {
            for below in [2, 1] {
                jobs.push((
                    scenario.clone(),
                    format!("delay at the frame, expand below {below} ms"),
                    Implementation::Stream(PlayoutConfig {
                        expand_below_target_ms: below,
                        stretch_from_pull_start: false,
                        ..PlayoutConfig::default()
                    }),
                ));
            }
        }
        if name.contains("busy") || name.contains("-300") || name.contains("spikes") {
            jobs.push((
                scenario.clone(),
                "no expand".to_owned(),
                with(|c| c.expand_below_target_ms = 1_000_000),
            ));
        }
        if scenario.receiver_stall.is_some_and(|stall| !stall.receiver) || name.contains("0.8 s") {
            jobs.push((
                scenario.clone(),
                "accelerate at most 1.5x".to_owned(),
                with(|c| c.accelerate_max_rate = 0.5),
            ));
        }
        if scenario.receiver_stall.is_some() || name.contains("busy") {
            jobs.push((
                scenario.clone(),
                "underrun raise held 2 s".to_owned(),
                with(|c| {
                    c.underrun_hold_ms = 2_000;
                    c.lone_underrun_hold_ms = 2_000;
                }),
            ));
        }
    }
    let rows = run_all(jobs);
    println!("\n## Variants of the new rules\n");
    table(&rows);
    println!("\n### Variants: receiver stall\n");
    recovery_table(&rows);
    println!("\n(networks took {:.0} s)", started.elapsed().as_secs_f64());
}

// ---- CPU ---------------------------------------------------------------------------------------

/// Decode + buffer + mix of `streams` streams of talk over a clean network, timed per 10 ms
/// pull (the inserts of the packets that came since the last pull included).
fn cpu(streams: usize, talks: &[(Vec<Sent>, Vec<f32>)]) -> (f64, f64, f64) {
    let seconds = 60.0;
    let mut mixer = Mixer::with_capacity(streams);
    for id in 0..streams {
        mixer
            .add(
                id as u64,
                PlayoutStream::new(PlayoutConfig::default()).unwrap(),
            )
            .ok()
            .unwrap();
    }
    let start = Instant::now();
    let mut paths: Vec<Path> = (0..streams)
        .map(|i| Path::new(Network::clean(), 100 + i as u64))
        .collect();
    // Each stream: one talk, starting at its own offset, looped, its arrivals precomputed.
    let mut arrivals: Vec<Vec<(f64, usize)>> = Vec::new();
    let mut times = Vec::new();
    for (i, path) in paths.iter_mut().enumerate() {
        let (sent, _) = &talks[i % talks.len()];
        let mut list = Vec::new();
        for (index, packet) in sent.iter().enumerate() {
            let sent_ms = (packet.frame as f64 + 1.0) * 20.0;
            if sent_ms > seconds * 1000.0 {
                break;
            }
            path.carry(sent_ms + (i as f64 * 7.0), &mut times);
            list.extend(times.iter().map(|t| (*t, index)));
        }
        list.sort_by(|a, b| a.0.total_cmp(&b.0));
        arrivals.push(list);
    }
    let mut next = vec![0usize; streams];
    let mut out = vec![0f32; 960];
    let mut costs = Vec::new();
    let pulls = (seconds * 100.0) as usize;
    for pull in 0..pulls {
        let now_ms = pull as f64 * 10.0;
        let began = Instant::now();
        for id in 0..streams {
            let (sent, _) = &talks[id % talks.len()];
            while let Some(&(arrival, index)) = arrivals[id].get(next[id]) {
                if arrival > now_ms {
                    break;
                }
                next[id] += 1;
                if let Some(stream) = mixer.stream_mut(id as u64) {
                    stream.insert(
                        sent[index].packet(),
                        start + Duration::from_nanos((arrival * 1e6) as u64),
                    );
                }
            }
        }
        let now = start + Duration::from_nanos((now_ms * 1e6) as u64);
        mixer.pull(&mut out, now, now);
        costs.push(began.elapsed().as_secs_f64() * 1e6);
    }
    std::hint::black_box(&out);
    costs.sort_by(f64::total_cmp);
    let mean = costs.iter().sum::<f64>() / costs.len() as f64;
    let p99 = costs[costs.len() * 99 / 100];
    let max = costs[costs.len() - 1];
    (mean, p99, max)
}

/// A scenario's packets with their arrival times (ms), as `run_with` makes them.
fn arrivals_of(scenario: &Scenario, clips: Vec<Vec<f32>>) -> Vec<(f64, Sent)> {
    let talker = Talker::with_source(scenario.source, clips, scenario.seed);
    let mut sender = Sender::with_talker(talker, scenario.dtx);
    let mut path = Path::new(
        scenario.network,
        scenario.seed.wrapping_mul(31).wrapping_add(7),
    )
    .with_route_change(scenario.route_change)
    .with_sender_timing(scenario.sender_timing);
    let frame_ms = 20.0 / (1.0 + scenario.sender_ppm * 1e-6);
    let mut list = Vec::new();
    let mut times = Vec::new();
    for frame in 0..(scenario.seconds * 50.0) as u64 {
        let Some(packet) = sender.next() else {
            continue;
        };
        path.carry((frame + 1) as f64 * frame_ms, &mut times);
        for t in &times {
            let mut t = *t;
            if let Some(stall) = scenario.receiver_stall
                && t >= stall.at_ms
                && t < stall.at_ms + stall.duration_ms
            {
                t = stall.at_ms + stall.duration_ms;
            }
            list.push((t, packet.clone()));
        }
    }
    list.sort_by(|a, b| a.0.total_cmp(&b.0));
    list
}

#[derive(Default)]
struct Timing {
    mean: f64,
    p99: f64,
    max: f64,
    pulls: usize,
    pull_allocations: usize,
    pull_frees: usize,
    pulls_allocating: usize,
}

/// One stream through a call, its insert and pull timed per 10 ms and its pulls watched for
/// allocations.
fn timed(arrivals: &[(f64, Sent)], scenario: &Scenario, mut playout: impl Playout) -> Timing {
    let seconds = scenario.seconds;
    let gap = scenario
        .receiver_stall
        .filter(|stall| stall.receiver)
        .map(|stall| (stall.at_ms, stall.duration_ms));
    let start = Instant::now();
    let mut out = vec![0f32; 960];
    let mut costs = Vec::new();
    let mut next = 0;
    let mut timing = Timing::default();
    for pull in 0..(seconds * 100.0) as usize {
        let mut now_ms = pull as f64 * 10.0;
        if let Some((at, length)) = gap
            && now_ms >= at
        {
            now_ms += length;
        }
        let began = Instant::now();
        while let Some((arrival, packet)) = arrivals.get(next) {
            if *arrival > now_ms {
                break;
            }
            playout.insert(packet, start + Duration::from_nanos((arrival * 1e6) as u64));
            next += 1;
        }
        let now = start + Duration::from_nanos((now_ms * 1e6) as u64);
        let ((), allocations, frees) = watched(|| playout.pull(&mut out, now, now));
        costs.push(began.elapsed().as_secs_f64() * 1e6);
        while playout.next_event().is_some() {}
        timing.pull_allocations += allocations;
        timing.pull_frees += frees;
        timing.pulls_allocating += usize::from(allocations + frees > 0);
    }
    std::hint::black_box(&out);
    costs.sort_by(f64::total_cmp);
    timing.mean = costs.iter().sum::<f64>() / costs.len() as f64;
    timing.p99 = costs[costs.len() * 99 / 100];
    timing.max = costs[costs.len() - 1];
    timing.pulls = costs.len();
    timing
}

fn cpu_table() {
    let talks: Vec<_> = (0..5)
        .map(|seed| encode_talk(60.0, true, 1000 + seed))
        .collect();
    println!("\n## CPU: decode + buffer + mix, microseconds per 10 ms of output (release)\n");
    println!("| streams | mean µs | p99 µs | max µs | mean µs per stream | % of one core |");
    println!("|---|---|---|---|---|---|");
    for streams in [1, 5, 25] {
        // Once to warm up, once measured.
        cpu(streams, &talks);
        let (mean, p99, max) = cpu(streams, &talks);
        println!(
            "| {streams} | {mean:.1} | {p99:.1} | {max:.1} | {:.1} | {:.2} |",
            mean / streams as f64,
            mean / 10_000.0 * 100.0
        );
    }

    // One stream, no mixer, through calls that take the new paths: a catch-up (the receiver's
    // stall, a long network stall), accelerate at up to twice the speed (a network stall),
    // expand (spiky jitter, a busy sender).
    let clips = speech_clips();
    let mut calls = Vec::new();
    calls.push(Scenario::talk(
        "speech, clean",
        Network::clean(),
        60.0,
        true,
    ));
    for (seconds, receiver, name) in [
        (1.3, true, "receiver stall 1.3 s"),
        (1.3, false, "network stall 1.3 s"),
        (2.5, false, "network stall 2.5 s"),
    ] {
        calls.push(Scenario {
            source: Source::ContinuousSpeech,
            receiver_stall: Some(ReceiverStall {
                at_ms: 20_000.0,
                duration_ms: seconds * 1000.0,
                receiver,
            }),
            ..Scenario::talk(
                &format!("continuous speech, {name}"),
                Network::clean(),
                60.0,
                false,
            )
        });
    }
    calls.push(Scenario::talk(
        "speech, 80 ms jitter + 250 ms spikes",
        Network {
            jitter: Jitter::Spiky {
                sd_ms: 80.0,
                spike_ms: 250.0,
                mean_interval_s: 20.0,
            },
            ..Network::clean()
        },
        60.0,
        false,
    ));
    calls.push(Scenario {
        source: Source::ContinuousSpeech,
        sender_timing: Some(SenderTiming {
            jitter_ms: 3.0,
            stall_ms: 40.0,
            stall_mean_interval_s: 10.0,
        }),
        ..Scenario::talk(
            "continuous speech, busy sender",
            Network::clean(),
            60.0,
            false,
        )
    });
    println!(
        "\n## One stream (no mixer): insert + pull per 10 ms, and what its pulls allocate (release)\n"
    );
    println!(
        "| call | implementation | mean µs | p99 µs | max µs | pulls | allocations in pulls | frees in pulls | pulls that allocate or free |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    for scenario in &calls {
        let arrivals = arrivals_of(scenario, clips.clone());
        for implementation in ["new rules", "neteq 1.0.4"] {
            let run = || match implementation {
                "new rules" => timed(
                    &arrivals,
                    scenario,
                    PlayoutStream::new(PlayoutConfig::default()).unwrap(),
                ),
                _ => timed(&arrivals, scenario, NetEqPlayout::new()),
            };
            run();
            let t = run();
            println!(
                "| {} | {} | {:.1} | {:.1} | {:.1} | {} | {} | {} | {} |",
                scenario.name,
                implementation,
                t.mean,
                t.p99,
                t.max,
                t.pulls,
                t.pull_allocations,
                t.pull_frees,
                t.pulls_allocating,
            );
        }
    }
}

/// ropus (neteq's decoder) against libopus on the same packets, as the harness's quality
/// measures see it: what neteq's quality figures carry from its decoder alone.
fn decoders() {
    let (sent, reference) = encode_talk(60.0, false, 77);
    let mut decoder = ropus::opus::decoder::OpusDecoder::new(48_000, 1).unwrap();
    let mut pcm = vec![0i16; 960];
    let mut quality = Quality::new();
    for packet in &sent {
        let samples = decoder
            .decode(Some(&packet.payload), &mut pcm, 960, false)
            .unwrap() as usize;
        assert_eq!(samples, 960);
        let clean = &reference[packet.frame as usize * FRAME..][..FRAME];
        if rms_dbfs(clean) > -40.0 {
            let out: Vec<f32> = pcm.iter().map(|s| *s as f32 / 32768.0).collect();
            quality.add(clean, &out);
        }
    }
    println!(
        "\n## Decoders: ropus 0.12.18 (fixed point, 16 bit) against libopus 1.5.2 (float), 60 s of speech, no loss\n"
    );
    println!(
        "LSD {:.3} dB, segmental SNR {:.1} dB over {} sound frames (identical decoders: 0 dB, 35 dB).",
        quality.lsd(),
        quality.seg_snr(),
        quality.frames
    );
}

// ---- A share's sound after a sender's stall ---------------------------------------------------

/// The share sound's settings with one change for each candidate: how long a packet the stream
/// ran dry for keeps the target raised, and how the delay comes down after it.
fn stall_candidates() -> Vec<(String, PlayoutConfig)> {
    // (name, raise held ms, drop every ms, drop after ms, drop above target ms, accelerate at most)
    // Each candidate keeps its raise as long after a lone dry spell as after one that repeats,
    // and counts the burst that ends one in the percentile, as a share's sound did before it had
    // rules of its own for both; the last row is the share's sound as it is now.
    let today = PlayoutConfig {
        min_target_ms: 40,
        ..PlayoutConfig::default()
    };
    let changes: [(&str, u32, u32, u32, u32, f32); 11] = [
        ("today: raise held 10 s", 10_000, 1_000, 2_000, 60, 1.0),
        ("raise held 5 s", 5_000, 1_000, 2_000, 60, 1.0),
        ("raise held 2 s", 2_000, 1_000, 2_000, 60, 1.0),
        ("raise held 1 s", 1_000, 1_000, 2_000, 60, 1.0),
        ("held 2 s, drop every 500 ms", 2_000, 500, 2_000, 60, 1.0),
        ("held 2 s, drops*", 2_000, 250, 500, 20, 1.0),
        (
            "held 2 s, accelerate <= 15 %",
            2_000,
            1_000,
            2_000,
            60,
            0.15,
        ),
        (
            "held 2 s, drops*, accelerate <= 15 %",
            2_000,
            250,
            500,
            20,
            0.15,
        ),
        (
            "held 2 s, drops*, accelerate <= 25 %",
            2_000,
            250,
            500,
            20,
            0.25,
        ),
        (
            "held 5 s, drops*, accelerate <= 15 %",
            5_000,
            250,
            500,
            20,
            0.15,
        ),
        (
            "held 10 s, drops*, accelerate <= 15 %",
            10_000,
            250,
            500,
            20,
            0.15,
        ),
    ];
    assert_eq!(
        (
            today.underrun_hold_ms,
            today.drop_interval_ms,
            today.drop_after_ms,
            today.drop_above_target_ms,
            today.accelerate_max_rate
        ),
        (10_000, 1_000, 2_000, 60, 1.0)
    );
    assert_eq!(
        (today.lone_underrun_hold_ms, today.burst_with_underrun),
        (10_000, false)
    );
    let mut candidates: Vec<(String, PlayoutConfig)> = changes
        .into_iter()
        .map(|(name, hold, interval, after, above, rate)| {
            (
                name.to_owned(),
                PlayoutConfig {
                    underrun_hold_ms: hold,
                    lone_underrun_hold_ms: hold,
                    drop_interval_ms: interval,
                    drop_after_ms: after,
                    drop_above_target_ms: above,
                    accelerate_max_rate: rate,
                    ..today
                },
            )
        })
        .collect();
    candidates.push((
        "built: lone 2 s, repeated 10 s, burst with it, drops*, accelerate <= 15 %".to_owned(),
        PlayoutConfig::stream_audio(),
    ));
    candidates
}

/// Runs `jobs` on every core, keeping their order.
fn in_parallel<T: Send>(jobs: Vec<Box<dyn FnOnce() -> T + Send + '_>>) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
    let jobs = std::sync::Mutex::new(jobs.into_iter().enumerate().collect::<VecDeque<_>>());
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let Some((index, job)) = jobs.lock().unwrap().pop_front() else {
                        break;
                    };
                    let out = job();
                    done.lock().unwrap().push((index, out));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, out)| out).collect()
}

fn seconds(ms: Option<f64>) -> String {
    ms.map_or("not back".to_owned(), |ms| format!("{:.1}", ms / 1000.0))
}

/// A share's sound through sender stalls (packets late, none lost) for each candidate: one stall,
/// stalls that come again and again, and ordinary jitter and loss.
fn sender_stall() {
    use common::stall::*;
    let started = Instant::now();
    let candidates = stall_candidates();
    let quiet = Network {
        base_ms: 20.0,
        jitter: Jitter::HalfNormal { sigma_ms: 1.0 },
        loss: Loss::None,
        duplicate: 0.0,
    };

    println!(
        "drops*: a frame dropped every 250 ms at most, once the delay has been more than 20 ms over the target for 500 ms (today: every 1 s, 60 ms, 2 s). accelerate <= x: at most that share of the output taken out (today: 15 % rising to 100 % at 500 ms over the target).\n"
    );
    println!("## One 300 ms sender stall at 8 s (40 s of sound)\n");
    println!(
        "| sound | candidate | lag before | peak | target raised (s) | back within 20 ms (s) | lag at +2/+4/+6/+8/+12 s | largest skip or repeat (ms) | largest in loud sound | most taken out in 1 s (ms) | frames dropped | period cuts |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|");
    let sounds = [
        ("music", stereo_music(40.0, 5)),
        ("music 2", stereo_music(40.0, 11)),
        ("notes", stereo_notes(40.0, 5)),
        ("tone", stereo_tone(40.0)),
    ];
    let mut jobs: Vec<Box<dyn FnOnce() -> String + Send + '_>> = Vec::new();
    for (sound_name, sound) in &sounds {
        for (name, config) in &candidates {
            let (sound_name, name, config) = (*sound_name, name.clone(), *config);
            jobs.push(Box::new(move || {
                let levels = Levels::of(sound);
                let arrivals = arrivals(&sound.sent, &[8_000.0], 300.0, quiet, 7);
                let run = play_share(&arrivals, 40.0, config);
                let d = descent(&run, &levels, 8_000.0, 300.0);
                let at = |s: usize| d.each_second[s].map_or("-".to_owned(), |l| format!("{l:.0}"));
                let dropped = d
                    .changes
                    .iter()
                    .filter(|c| c.cause == Cause::FrameDropped)
                    .count();
                let cuts: u64 = d
                    .changes
                    .iter()
                    .filter(|c| c.cause == Cause::PeriodsOut)
                    .map(|c| c.count)
                    .sum();
                format!(
                    "| {sound_name} | {name} | {:.0} | {:.0} | {} | {} | {}/{}/{}/{}/{} | {:.1} | {:.1} | {:.0} | {dropped} | {cuts} |",
                    d.before_ms,
                    d.peak_ms,
                    seconds(d.target_back_ms),
                    seconds(d.back_ms),
                    at(2),
                    at(4),
                    at(6),
                    at(8),
                    at(12),
                    d.largest_ms(),
                    d.largest_loud_ms(),
                    d.most_taken_in_a_second_ms(),
                )
            }));
        }
    }
    for row in in_parallel(jobs) {
        println!("{row}");
    }

    println!(
        "\n## 300 ms sender stalls again and again, from 5 s to 55 s (60 s of sound; counted from 4 s)\n"
    );
    println!(
        "| sound | stalls every | candidate | stalls | underruns heard | concealment played while dry (ms) | mean lag (ms) | greatest lag (ms) | frames dropped |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    let music = stereo_music(60.0, 5);
    let notes = stereo_notes(60.0, 5);
    let mut jobs: Vec<Box<dyn FnOnce() -> String + Send + '_>> = Vec::new();
    for (sound_name, sound) in [("music", &music), ("notes", &notes)] {
        for every_s in [3.0, 8.0, 15.0] {
            for (name, config) in &candidates {
                let (name, config) = (name.clone(), *config);
                jobs.push(Box::new(move || {
                    let stalls = every(5_000.0, every_s * 1000.0, 55_000.0);
                    let arrivals = arrivals(&sound.sent, &stalls, 300.0, quiet, 7);
                    let run = play_share(&arrivals, 60.0, config);
                    let s = summary(&run, 4_000.0);
                    format!(
                        "| {sound_name} | {every_s} s | {name} | {} | {} | {:.0} | {:.0} | {:.0} | {} |",
                        stalls.len(),
                        s.underruns,
                        s.inserted_ms,
                        s.mean_lag_ms,
                        s.max_lag_ms,
                        s.dropped
                    )
                }));
            }
        }
    }
    for row in in_parallel(jobs) {
        println!("{row}");
    }

    println!("\n## Ordinary jitter and loss, no stall (60 s of music; counted from 4 s)\n");
    println!(
        "| path | candidate | underruns heard | concealment played while dry (ms) | lost | concealed (ms) | mean lag (ms) | greatest lag (ms) | frames dropped | taken out by periods (ms) |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|");
    let paths = [
        (
            "jitter 30 ms (half-normal sigma)",
            Network {
                jitter: Jitter::HalfNormal { sigma_ms: 30.0 },
                ..Network::clean()
            },
        ),
        (
            "jitter 30 ms (lognormal sd)",
            Network {
                jitter: Jitter::LogNormal { sd_ms: 30.0 },
                ..Network::clean()
            },
        ),
        (
            "1 % loss",
            Network {
                loss: Loss::Random(0.01),
                ..Network::clean()
            },
        ),
        (
            "3 % loss",
            Network {
                loss: Loss::Random(0.03),
                ..Network::clean()
            },
        ),
        (
            "10 % loss",
            Network {
                loss: Loss::Random(0.10),
                ..Network::clean()
            },
        ),
    ];
    let mut jobs: Vec<Box<dyn FnOnce() -> String + Send + '_>> = Vec::new();
    for (path, network) in paths {
        for (name, config) in &candidates {
            let (name, config, music) = (name.clone(), *config, &music);
            jobs.push(Box::new(move || {
                let arrivals = arrivals(&music.sent, &[], 0.0, network, 13);
                let run = play_share(&arrivals, 60.0, config);
                let s = summary(&run, 4_000.0);
                format!(
                    "| {path} | {name} | {} | {:.0} | {} | {:.0} | {:.0} | {:.0} | {} | {:.0} |",
                    s.underruns,
                    s.inserted_ms,
                    s.lost,
                    s.concealed_ms,
                    s.mean_lag_ms,
                    s.max_lag_ms,
                    s.dropped,
                    s.accelerated_ms
                )
            }));
        }
    }
    for row in in_parallel(jobs) {
        println!("{row}");
    }
    println!(
        "\n(sender stalls took {:.0} s)",
        started.elapsed().as_secs_f64()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--sender-stall") {
        sender_stall();
        return;
    }
    let quick = args.iter().any(|a| a == "--quick");
    let cpu_only = args.iter().any(|a| a == "--cpu");
    let only = args
        .iter()
        .position(|a| a == "--only")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str);
    println!("libopus: {}", pylon_voice_playout::opus::version());
    if !cpu_only {
        networks(quick, only);
        decoders();
    }
    cpu_table();
}
