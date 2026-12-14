//! The measurement suites. Each writes a CSV with every number and a Markdown
//! table with the summary into the output directory.

use crate::cand::{self, Spec};
use crate::dsp::{self, BLOCK, FS};
use crate::metrics as m;
use crate::signals::{self as sg, AecCase, EchoPath, NoiseKind, Scene, Speech};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

pub struct Ctx {
    pub speech: Speech,
    pub out: PathBuf,
    pub only: Vec<String>,
    pub threads: usize,
    pub lags: Mutex<BTreeMap<String, usize>>,
}

impl Ctx {
    pub fn specs(&self, family_filter: impl Fn(&Spec) -> bool) -> Vec<Spec> {
        cand::all()
            .into_iter()
            .filter(|s| family_filter(s))
            .filter(|s| self.only.is_empty() || self.only.iter().any(|o| s.name.contains(o.as_str())))
            .collect()
    }
}

/// Runs a candidate over a scene, 10 ms at a time: render then capture.
pub fn process(spec: &Spec, scene: &Scene) -> Vec<f32> {
    let mut p = (spec.make)(scene.hint_ms);
    let mut out = vec![0.0f32; scene.mic.len()];
    for b in 0..scene.mic.len() / BLOCK {
        let r = b * BLOCK..(b + 1) * BLOCK;
        p.render(&scene.far[r.clone()]);
        p.capture(&scene.mic[r.clone()], &mut out[r]);
    }
    out
}

/// Output latency of a candidate in samples, from clean near-end speech.
pub fn lag_of(ctx: &Ctx, spec: &Spec) -> usize {
    if let Some(&l) = ctx.lags.lock().unwrap().get(spec.name) {
        return l;
    }
    let scene = sg::ns_scene(&ctx.speech, 0, None, 20.0, 1);
    let out = process(spec, &scene);
    let l = m::estimate_lag(&out, &scene.near, FS / 10);
    ctx.lags.lock().unwrap().insert(spec.name.to_string(), l);
    l
}

/// Runs jobs on `threads` worker threads; results come back in job order.
fn par_map<T: Sync, R: Send>(threads: usize, jobs: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..jobs.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..threads.max(1) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= jobs.len() {
                    break;
                }
                let r = f(&jobs[i]);
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    results.into_inner().unwrap().into_iter().map(|r| r.unwrap()).collect()
}

fn f1(x: f64) -> String {
    if x.is_finite() {
        format!("{x:.1}")
    } else {
        "-".into()
    }
}
fn fo(x: Option<f64>) -> String {
    x.map(|v| format!("{v:.2}")).unwrap_or_else(|| "never".into())
}

fn write(path: &Path, s: &str) {
    std::fs::write(path, s).unwrap();
    eprintln!("wrote {}", path.display());
}

// ------------------------------------------------------------------- calib
pub fn calib(ctx: &Ctx) {
    let specs = ctx.specs(|_| true);
    let lags = par_map(ctx.threads, &specs, |s| (s.name, lag_of(ctx, s)));
    let mut md = String::from("| config | output latency (samples) | ms |\n|---|---:|---:|\n");
    for (n, l) in lags {
        let _ = writeln!(md, "| {n} | {l} | {:.2} |", l as f64 * 1000.0 / FS as f64);
    }
    write(&ctx.out.join("latency.md"), &md);
}

// ------------------------------------------------------------------- AEC
pub fn aec_cases() -> Vec<AecCase> {
    let base = |d: f64, rt: f64, e: f64| AecCase {
        path: EchoPath { rt60: rt, delay_ms: d, nonlinear: false, drift_ppm: 0.0, delay_change: None, seed: 1000 + (rt * 10.0) as u64 },
        echo_rel_db: e,
        hint_err_ms: 0.0,
        noise: None,
    };
    let mut v = Vec::new();
    for d in [20.0, 60.0, 120.0, 250.0] {
        for rt in [0.2, 0.4, 0.8] {
            for e in [0.0, -10.0, -30.0] {
                v.push(base(d, rt, e));
            }
        }
    }
    for d in [20.0, 60.0, 120.0, 250.0] {
        for e in [0.0, -10.0] {
            let mut c = base(d, 0.4, e);
            c.path.nonlinear = true;
            v.push(c);
        }
    }
    for d in [20.0, 60.0, 120.0, 250.0] {
        for err in [-30.0, 30.0] {
            let mut c = base(d, 0.4, -10.0);
            c.hint_err_ms = err;
            v.push(c);
        }
    }
    for d in [20.0, 60.0, 120.0, 250.0] {
        let mut c = base(d, 0.4, -10.0);
        c.path.delay_change = Some((15.0, 20.0));
        v.push(c);
    }
    // 100 ppm: the loudspeaker's clock fast, as far apart as device clocks usually are. -300 ppm:
    // slow and further, where AEC3 loses the echo for seconds at a time.
    for ppm in [100.0, -300.0] {
        for d in [60.0, 120.0] {
            let mut c = base(d, 0.4, -10.0);
            c.path.drift_ppm = ppm;
            v.push(c);
        }
    }
    for (k, snr) in [(NoiseKind::Fan, 20.0), (NoiseKind::Babble, 10.0)] {
        let mut c = base(60.0, 0.4, -10.0);
        c.noise = Some((k, snr));
        v.push(c);
    }
    v
}

pub struct AecRow {
    pub cand: String,
    pub case: String,
    pub erle_mean: Option<f64>,
    pub erle_all: Option<f64>,
    pub conv20: Option<f64>,
    pub conv_after_jump: Option<f64>,
    pub erle_after_jump: Option<f64>,
    pub residual_db: f64,
    pub dt_atten: f64,
    pub dt_energy: f64,
    pub dt_lsd: f64,
    pub ns_atten: f64,
    pub ns_lsd: f64,
    pub trace: Vec<(f64, Option<f64>)>,
}

pub fn aec(ctx: &Ctx) -> Vec<AecRow> {
    let specs = ctx.specs(|s| s.name.contains("aec") || s.name.ends_with(".full") || s.name == "passthrough");
    for s in &specs {
        lag_of(ctx, s);
    }
    let cases = aec_cases();
    eprintln!("aec: {} cases x {} configs", cases.len(), specs.len());
    let scenes: Vec<Scene> = par_map(ctx.threads, &cases, |c| sg::aec_scene(&ctx.speech, c));
    let jobs: Vec<(usize, usize)> = (0..specs.len()).flat_map(|s| (0..scenes.len()).map(move |c| (s, c))).collect();
    let rows = par_map(ctx.threads, &jobs, |&(si, ci)| {
        let spec = &specs[si];
        let sc = &scenes[ci];
        let lag = lag_of(ctx, spec);
        let out = m::align(&process(spec, sc), lag);
        let trace = m::erle_trace(&sc.echo, &out, sc.far_single);
        let mut interf = sc.echo.clone();
        dsp::add(&mut interf, &sc.noise);
        let jump = sc.delay_change_at.map(|s| s as f64 / FS as f64);
        AecRow {
            cand: spec.name.into(),
            case: sc.name.clone(),
            erle_mean: m::mean_active(&trace, 5.0, 25.0),
            erle_all: m::mean_active(&trace, 0.0, 25.0),
            conv20: m::convergence_time(&trace, 0.0, 20.0),
            conv_after_jump: jump.and_then(|j| m::convergence_time(&trace, j, 20.0)),
            erle_after_jump: jump.and_then(|j| m::mean_active(&trace, j, j + 5.0)),
            residual_db: m::residual_level(&sc.echo, &out, sc.far_single, 5.0),
            dt_atten: m::speech_attenuation_tf(&sc.near, &interf, &out, sc.double_talk),
            dt_energy: m::energy_ratio(&sc.near, &out, sc.double_talk),
            dt_lsd: m::lsd(&sc.near, &out, sc.double_talk),
            ns_atten: m::speech_attenuation_tf(&sc.near, &interf, &out, sc.near_single),
            ns_lsd: m::lsd(&sc.near, &out, sc.near_single),
            trace,
        }
    });
    let mut csv = String::from("config,case,erle_mean_5_25,erle_mean_0_25,conv20_s,conv20_after_jump_s,erle_5s_after_jump,residual_dbfs,dt_near_atten_db,dt_out_minus_near_db,dt_lsd_db,nearsingle_atten_db,nearsingle_lsd_db\n");
    let mut tr = String::from("config,case,t_s,erle_db\n");
    for r in &rows {
        let o = |x: Option<f64>| x.map(|v| format!("{v:.2}")).unwrap_or_default();
        let _ = writeln!(
            csv,
            "{},{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}",
            r.cand, r.case, o(r.erle_mean), o(r.erle_all), o(r.conv20), o(r.conv_after_jump), o(r.erle_after_jump),
            r.residual_db, r.dt_atten, r.dt_energy, r.dt_lsd, r.ns_atten, r.ns_lsd
        );
        for (t, e) in &r.trace {
            if let Some(e) = e {
                let _ = writeln!(tr, "{},{},{:.2},{:.2}", r.cand, r.case, t, e);
            }
        }
    }
    write(&ctx.out.join("aec.csv"), &csv);
    write(&ctx.out.join("aec_erle_trace.csv"), &tr);
    write(&ctx.out.join("aec.md"), &aec_md(&rows));
    rows
}

fn aec_md(rows: &[AecRow]) -> String {
    let mut cands: Vec<String> = rows.iter().map(|r| r.cand.clone()).collect();
    cands.dedup();
    cands.sort();
    cands.dedup();
    let get = |c: &str, case: &str| rows.iter().find(|r| r.cand == c && r.case == case);
    let mut md = String::new();
    let section = |md: &mut String, title: &str, cases: &[String], cols: &[(&str, &dyn Fn(&AecRow) -> String)]| {
        let _ = writeln!(md, "\n### {title}\n");
        let _ = write!(md, "| case | config |");
        for (h, _) in cols {
            let _ = write!(md, " {h} |");
        }
        let _ = write!(md, "\n|---|---|");
        for _ in cols {
            let _ = write!(md, "---:|");
        }
        md.push('\n');
        for case in cases {
            for c in &cands {
                if let Some(r) = get(c, case) {
                    let _ = write!(md, "| {case} | {c} |");
                    for (_, f) in cols {
                        let _ = write!(md, " {} |", f(r));
                    }
                    md.push('\n');
                }
            }
        }
    };
    let all_cases: Vec<String> = {
        let mut v: Vec<String> = rows.iter().map(|r| r.case.clone()).collect();
        v.dedup();
        let mut seen = std::collections::HashSet::new();
        v.retain(|x| seen.insert(x.clone()));
        v
    };
    let grid: Vec<String> = all_cases.iter().filter(|c| !c.contains('_') || c.matches('_').count() == 2).cloned().collect();
    let main_cols: Vec<(&str, &dyn Fn(&AecRow) -> String)> = vec![
        ("ERLE 5-25 s (dB)", &|r| r.erle_mean.map(f1).unwrap_or("-".into())),
        ("to 20 dB (s)", &|r| fo(r.conv20)),
        ("residual (dBFS)", &|r| f1(r.residual_db)),
        ("DT near atten (dB)", &|r| f1(r.dt_atten)),
        ("DT LSD (dB)", &|r| f1(r.dt_lsd)),
        ("near-only after (dB)", &|r| f1(r.ns_atten)),
    ];
    section(&mut md, "Linear echo path grid (delay, RT60, echo relative to near speech)", &grid, &main_cols);
    let other: Vec<String> = all_cases.iter().filter(|c| !grid.contains(c)).cloned().collect();
    let mut cols2 = main_cols;
    cols2.insert(2, ("to 20 dB after jump (s)", &|r| if r.case.contains("jump") { fo(r.conv_after_jump) } else { "".into() }));
    cols2.insert(3, ("ERLE 5 s after jump", &|r| r.erle_after_jump.map(f1).unwrap_or_default()));
    section(&mut md, "Variants: soft clip, wrong reported delay, delay jump, drift, noise", &other, &cols2);
    md
}

// ------------------------------------------------------------------- near-only, NS
pub struct NsRow {
    pub cand: String,
    pub scene: String,
    pub sisdr_in: f64,
    pub sisdr_out: f64,
    pub specsnr_in: f64,
    pub specsnr_out: f64,
    pub pause_atten: f64,
    pub speech_atten: f64,
    pub lsd: f64,
}

fn ns_metrics(cand: &str, sc: &Scene, out: &[f32]) -> NsRow {
    let r = (FS / 2, sc.mic.len() - FS / 10);
    NsRow {
        cand: cand.into(),
        scene: sc.name.clone(),
        sisdr_in: m::si_sdr(&sc.near, &sc.mic, r),
        sisdr_out: m::si_sdr(&sc.near, out, r),
        specsnr_in: m::spectral_snr(&sc.near, &sc.mic, r),
        specsnr_out: m::spectral_snr(&sc.near, out, r),
        pause_atten: m::pause_attenuation(&sc.near, &sc.mic, out, r),
        speech_atten: m::speech_attenuation_tf(&sc.near, &sc.noise, out, r),
        lsd: m::lsd(&sc.near, out, r),
    }
}

pub fn ns_scenes(sp: &Speech) -> Vec<Scene> {
    let mut v = Vec::new();
    for voice in [0, 1] {
        v.push(sg::ns_scene(sp, voice, None, 30.0, 500));
        for k in [NoiseKind::Fan, NoiseKind::Keyboard, NoiseKind::Babble] {
            for snr in [20.0, 10.0, 0.0] {
                v.push(sg::ns_scene(sp, voice, Some((k, snr)), 30.0, 500 + snr as u64));
            }
        }
    }
    v
}

pub fn export_ns(ctx: &Ctx) {
    let dir = ctx.out.join("ns_inputs");
    std::fs::create_dir_all(&dir).unwrap();
    for sc in ns_scenes(&ctx.speech) {
        sg::write_wav(&dir.join(format!("{}.wav", sc.name)), &sc.mic);
    }
    eprintln!("wrote NS inputs to {}", dir.display());
}

pub fn ns(ctx: &Ctx) -> Vec<NsRow> {
    let specs = ctx.specs(|s| s.name.contains("ns") || s.name == "nnnoiseless" || s.name == "passthrough" || s.name.ends_with(".full") || s.name.contains(".aec"));
    let scenes = ns_scenes(&ctx.speech);
    let jobs: Vec<(usize, usize)> = (0..specs.len()).flat_map(|s| (0..scenes.len()).map(move |c| (s, c))).collect();
    let mut rows = par_map(ctx.threads, &jobs, |&(si, ci)| {
        let spec = &specs[si];
        let sc = &scenes[ci];
        // AEC-only configs are run on clean speech only (distortion with nothing to cancel).
        if spec.name.contains(".aec") && !spec.name.ends_with("+ns") && !sc.name.ends_with("clean") {
            return None;
        }
        let lag = lag_of(ctx, spec);
        let out = m::align(&process(spec, sc), lag);
        Some(ns_metrics(spec.name, sc, &out))
    })
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    // Outputs processed elsewhere (the Electron client's RNNoise WASM build).
    let ext = ctx.out.join("external");
    if let Ok(dirs) = std::fs::read_dir(&ext) {
        for d in dirs.flatten() {
            let name = d.file_name().to_string_lossy().to_string();
            for sc in &scenes {
                let f = d.path().join(format!("{}.wav", sc.name));
                if f.exists() {
                    let out = sg::read_wav_f32(&f);
                    let lag = m::estimate_lag(&out, &sc.near, FS / 10);
                    let mut o = m::align(&out, lag);
                    o.resize(sc.mic.len(), 0.0);
                    rows.push(ns_metrics(&format!("{name}.ext-lag{lag}"), sc, &o));
                }
            }
        }
    }
    let mut csv = String::from("config,scene,sisdr_in_db,sisdr_out_db,sisdr_gain_db,specsnr_in_db,specsnr_out_db,specsnr_gain_db,pause_noise_atten_db,speech_atten_tf_db,delta_snr_db,lsd_db\n");
    for r in &rows {
        let _ = writeln!(
            csv,
            "{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}",
            r.cand, r.scene, r.sisdr_in, r.sisdr_out, r.sisdr_out - r.sisdr_in, r.specsnr_in, r.specsnr_out, r.specsnr_out - r.specsnr_in, r.pause_atten, r.speech_atten,
            r.pause_atten - r.speech_atten, r.lsd
        );
    }
    write(&ctx.out.join("ns.csv"), &csv);
    let mut md = String::from("| scene | config | spectral SNR in | out | gain | noise atten in pauses | speech atten | ΔSNR | LSD |\n|---|---|---:|---:|---:|---:|---:|---:|---:|\n");
    let mut sorted: Vec<&NsRow> = rows.iter().collect();
    sorted.sort_by(|a, b| a.scene.cmp(&b.scene).then(a.cand.cmp(&b.cand)));
    for r in sorted {
        let _ = writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.scene, r.cand, f1(r.specsnr_in), f1(r.specsnr_out), f1(r.specsnr_out - r.specsnr_in), f1(r.pause_atten),
            f1(r.speech_atten), f1(r.pause_atten - r.speech_atten), f1(r.lsd)
        );
    }
    write(&ctx.out.join("ns.md"), &md);
    rows
}

// ------------------------------------------------------------------- AGC
pub fn agc(ctx: &Ctx) {
    let specs = ctx.specs(|s| s.name.contains("agc") || s.name.ends_with(".full") || s.name == "passthrough");
    let scenes = vec![
        sg::agc_scene(&ctx.speech, Some(-40.0), None, 900),
        sg::agc_scene(&ctx.speech, None, Some(-6.0), 900),
        sg::agc_scene(&ctx.speech, Some(-16.0), None, 900),
    ];
    let jobs: Vec<(usize, usize)> = (0..specs.len()).flat_map(|s| (0..scenes.len()).map(move |c| (s, c))).collect();
    let rows = par_map(ctx.threads, &jobs, |&(si, ci)| {
        let spec = &specs[si];
        let sc = &scenes[ci];
        let lag = lag_of(ctx, spec);
        let out = m::align(&process(spec, sc), lag);
        (spec.name, sc.name.clone(), dsp::active_level_db(&sc.near), m::agc(&sc.near, &sc.mic, &out))
    });
    let mut csv = String::from("config,scene,in_active_dbfs,turn_levels_dbfs,settle_s,pause_noise_in_dbfs,pause_noise_out_start_dbfs,pause_noise_out_end_dbfs,clipped_samples\n");
    let mut md = String::from("| scene (input active level) | config | turn 1 out | turn 4 out | settles (s) | noise in | pause noise out, start → end of each 3 s pause | clipped |\n|---|---|---:|---:|---:|---:|---|---:|\n");
    for (c, s, lvl, r) in &rows {
        let j = |v: &[f64]| v.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>().join(" ");
        let _ = writeln!(
            csv,
            "{c},{s},{lvl:.1},{},{},{:.1},{},{},{}",
            j(&r.turn_levels), fo(r.settle_s), r.pause_noise_in_db, j(&r.pause_noise_out_first_db), j(&r.pause_noise_out_last_db), r.clipped
        );
        let pauses: Vec<String> = r
            .pause_noise_out_first_db
            .iter()
            .zip(&r.pause_noise_out_last_db)
            .map(|(a, b)| format!("{a:.0}→{b:.0}"))
            .collect();
        let _ = writeln!(
            md,
            "| {s} ({lvl:.1}) | {c} | {} | {} | {} | {} | {} | {} |",
            f1(r.first_turn_db), f1(r.last_turn_db), fo(r.settle_s), f1(r.pause_noise_in_db), pauses.join(", "), r.clipped
        );
    }
    write(&ctx.out.join("agc.csv"), &csv);
    write(&ctx.out.join("agc.md"), &md);
}

// ------------------------------------------------------------------- cost
pub fn cost(ctx: &Ctx, reps: usize) {
    let specs = ctx.specs(|_| true);
    let mut c = aec_cases()[0].clone();
    c.path.delay_ms = 60.0;
    c.path.rt60 = 0.4;
    c.echo_rel_db = -10.0;
    c.noise = Some((NoiseKind::Fan, 20.0));
    let sc = sg::aec_scene(&ctx.speech, &c);
    let nblocks = sc.mic.len() / BLOCK;
    let warm = 100;
    let mut md = String::from(
        "| config | mean µs/10 ms | p99 µs | max µs | max after warm-up µs | construct µs | heap after construct (KiB) | peak heap while running (KiB) | allocs per block (steady) | latency (ms) |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n",
    );
    let mut csv = String::from("config,mean_us,p50_us,p99_us,max_us,max_after_warmup_us,construct_us,heap_construct_bytes,heap_peak_bytes,allocs_steady,blocks_steady,latency_samples\n");
    for spec in &specs {
        let lag = lag_of(ctx, spec);
        let mut all_ns: Vec<u64> = Vec::with_capacity(nblocks * reps);
        let mut construct_us = 0.0;
        let mut heap_construct = 0isize;
        let mut heap_peak = 0isize;
        let mut allocs_steady = 0u64;
        for rep in 0..reps {
            let before = crate::alloc::snap();
            let t0 = Instant::now();
            let mut p = (spec.make)(sc.hint_ms);
            let ct = t0.elapsed().as_secs_f64() * 1e6;
            let after = crate::alloc::snap();
            crate::alloc::reset_peak();
            let mut out = vec![0.0f32; BLOCK];
            let mut steady_start = None;
            for b in 0..nblocks {
                if b == warm {
                    steady_start = Some(crate::alloc::snap());
                }
                let r = b * BLOCK..(b + 1) * BLOCK;
                let t = Instant::now();
                p.render(&sc.far[r.clone()]);
                p.capture(&sc.mic[r], &mut out);
                let e = t.elapsed().as_nanos() as u64;
                all_ns.push(e);
            }
            let end = crate::alloc::snap();
            if rep == 0 {
                construct_us = ct;
                heap_construct = after.live as isize - before.live as isize;
                heap_peak = crate::alloc::peak() as isize - before.live as isize;
                allocs_steady = end.count - steady_start.unwrap().count;
            }
            drop(p);
        }
        // Per-rep warm-up blocks excluded from max-after-warm-up.
        let steady: Vec<u64> = all_ns.chunks(nblocks).flat_map(|c| c[warm..].iter().copied()).collect();
        let mut sorted = all_ns.clone();
        sorted.sort_unstable();
        let mean = all_ns.iter().sum::<u64>() as f64 / all_ns.len() as f64 / 1000.0;
        let p50 = sorted[sorted.len() / 2] as f64 / 1000.0;
        let p99 = sorted[(sorted.len() as f64 * 0.99) as usize] as f64 / 1000.0;
        let max = *sorted.last().unwrap() as f64 / 1000.0;
        let max_steady = *steady.iter().max().unwrap() as f64 / 1000.0;
        let _ = writeln!(
            csv,
            "{},{mean:.2},{p50:.2},{p99:.2},{max:.1},{max_steady:.1},{construct_us:.0},{heap_construct},{heap_peak},{allocs_steady},{},{lag}",
            spec.name,
            nblocks - warm
        );
        let _ = writeln!(
            md,
            "| {} | {mean:.1} | {p99:.1} | {max:.0} | {max_steady:.0} | {construct_us:.0} | {:.0} | {:.0} | {:.2} | {:.2} |",
            spec.name,
            heap_construct as f64 / 1024.0,
            heap_peak as f64 / 1024.0,
            allocs_steady as f64 / (nblocks - warm) as f64,
            lag as f64 * 1000.0 / FS as f64
        );
        eprintln!("cost {}: mean {mean:.1} µs p99 {p99:.1} max {max:.0}", spec.name);
    }
    let _ = writeln!(
        md,
        "\nScene: {} (50 s, far + near + fan noise), {} blocks x {reps} runs. Allocation counts cover {}.",
        sc.name,
        nblocks,
        if crate::alloc::COVERS_C { "C, C++ and Rust (malloc interposed)" } else { "Rust code only (global allocator)" }
    );
    write(&ctx.out.join("cost.csv"), &csv);
    write(&ctx.out.join("cost.md"), &md);
}

// ------------------------------------------------------------------- probe
/// Describes the speech sources: duration, active level, median F0.
pub fn probe(ctx: &Ctx) {
    let sp = &ctx.speech;
    let mut md = String::from("| source | seconds | active level (dBFS) | median F0 (Hz) |\n|---|---:|---:|---:|\n");
    let mut list: Vec<(&str, &Vec<f32>)> = vec![("far_moreau", &sp.far), ("near_tts", &sp.near_tts), ("near_secretbroker", &sp.near_human)];
    let names = ["babble_erock", "babble_rancid", "babble_yottie", "babble_apostateabe"];
    for (n, b) in names.iter().zip(&sp.babble) {
        list.push((n, b));
    }
    for (n, x) in list {
        let _ = writeln!(md, "| {n} | {:.1} | {:.1} | {:.0} |", x.len() as f64 / FS as f64, dsp::active_level_db(x), median_f0(x));
    }
    write(&ctx.out.join("speech.md"), &md);
    print!("{md}");
}

fn median_f0(x: &[f32]) -> f64 {
    // Decimate by 4 (12 kHz) after a 2 kHz low-pass, autocorrelation per 40 ms frame.
    let mut y = x.to_vec();
    dsp::lowpass4(&mut y, 1500.0);
    let y: Vec<f32> = y.iter().step_by(4).copied().collect();
    let fs = FS as f64 / 4.0;
    let frame = (0.04 * fs) as usize;
    let lvl = dsp::active_level_db(x);
    let mut f0s = Vec::new();
    let mut s = 0;
    while s + frame * 2 < y.len() {
        let f = &y[s..s + frame];
        if dsp::rms_db(f) > lvl - 10.0 {
            let e0: f64 = f.iter().map(|&v| (v as f64).powi(2)).sum();
            let (mut best, mut bl) = (0.0, 0);
            for lag in (fs / 400.0) as usize..(fs / 60.0) as usize {
                let c: f64 = (0..frame).map(|i| y[s + i] as f64 * y[s + i + lag] as f64).sum::<f64>() / e0;
                if c > best {
                    best = c;
                    bl = lag;
                }
            }
            if best > 0.5 {
                f0s.push(fs / bl as f64);
            }
        }
        s += frame;
    }
    f0s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if f0s.is_empty() {
        f64::NAN
    } else {
        f0s[f0s.len() / 2]
    }
}

/// Writes a few scenes and their outputs as WAV for listening.
pub fn listen(ctx: &Ctx) {
    let dir = ctx.out.join("listen");
    std::fs::create_dir_all(&dir).unwrap();
    let specs = ctx.specs(|s| s.name.ends_with(".aec") || s.name.ends_with(".full"));
    let mut c = aec_cases()[0].clone();
    c.path.delay_ms = 120.0;
    c.path.rt60 = 0.4;
    c.echo_rel_db = 0.0;
    let sc = sg::aec_scene(&ctx.speech, &c);
    sg::write_wav(&dir.join(format!("{}_mic.wav", sc.name)), &sc.mic);
    for s in &specs {
        let out = process(s, &sc);
        sg::write_wav(&dir.join(format!("{}_{}.wav", sc.name, s.name)), &out);
    }
}

/// Per-band latency and gain on clean speech with nothing to cancel: shows
/// whether a pipeline's band split puts its bands back in line.
pub fn bandlag(ctx: &Ctx) {
    let specs = ctx.specs(|_| true);
    let sc = sg::ns_scene(&ctx.speech, 0, None, 20.0, 1);
    let bands: [(&str, f64, f64); 4] = [("0.1-4k", 100.0, 4000.0), ("4-8k", 4000.0, 7500.0), ("8.5-15k", 8500.0, 15000.0), ("16.5-20k", 16500.0, 20000.0)];
    let band = |x: &[f32], lo: f64, hi: f64| {
        let mut y = x.to_vec();
        dsp::highpass4(&mut y, lo);
        dsp::lowpass4(&mut y, hi);
        y
    };
    let mut md = String::from("| config | band | lag (samples) | normalised xcorr at lag | out/in level (dB) |\n|---|---|---:|---:|---:|\n");
    for s in &specs {
        let out = process(s, &sc);
        for (n, lo, hi) in bands {
            let a = band(&out, lo, hi);
            let b = band(&sc.mic, lo, hi);
            let lag = m::estimate_lag(&a, &b, FS / 10);
            let al = m::align(&a, lag);
            let num: f64 = al.iter().zip(&b).map(|(x, y)| *x as f64 * *y as f64).sum();
            let den = (dsp::power(&al) * dsp::power(&b)).sqrt() * b.len() as f64;
            let _ = writeln!(md, "| {} | {n} | {lag} | {:.3} | {:.1} |", s.name, num / den, dsp::rms_db(&a) - dsp::rms_db(&b));
        }
    }
    write(&ctx.out.join("bandlag.md"), &md);
}

/// Pure tones through each configuration: level of everything that is not the
/// tone (distortion, aliasing, noise) relative to the tone, last second of 3 s.
pub fn tones(ctx: &Ctx) {
    let specs = ctx.specs(|_| true);
    let freqs = [440.0, 1000.0, 3000.0, 7000.0, 9000.0, 12000.0, 17000.0];
    let mut md = String::from("| config |");
    for f in freqs {
        let _ = write!(md, " {f} Hz gain / rest (dB) |");
    }
    md += "\n|---|";
    for _ in freqs {
        md += "---:|";
    }
    md += "\n";
    for s in &specs {
        let _ = write!(md, "| {} |", s.name);
        for f in freqs {
            let n = 3 * FS;
            let x: Vec<f32> = (0..n).map(|i| (0.1 * (2.0 * std::f64::consts::PI * f * i as f64 / FS as f64).sin()) as f32).collect();
            let sc = Scene {
                name: "tone".into(),
                far: vec![0.0; n],
                mic: x.clone(),
                near: x.clone(),
                echo: vec![0.0; n],
                noise: vec![0.0; n],
                hint_ms: 60,
                far_single: (0, 0),
                double_talk: (0, 0),
                near_single: (0, n),
                delay_change_at: None,
            };
            let out = process(s, &sc);
            let seg = &out[2 * FS..3 * FS];
            let (mut a, mut b) = (0.0f64, 0.0f64);
            for (i, &v) in seg.iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * f * (2 * FS + i) as f64 / FS as f64;
                a += v as f64 * ph.sin();
                b += v as f64 * ph.cos();
            }
            a *= 2.0 / FS as f64;
            b *= 2.0 / FS as f64;
            let tone_p = (a * a + b * b) / 2.0;
            let total = dsp::power(seg);
            let rest = (total - tone_p).max(1e-20);
            let _ = write!(md, " {:.1} / {:.1} |", dsp::db(tone_p) - dsp::db(0.005), dsp::db(rest) - dsp::db(tone_p));
        }
        md.push('\n');
    }
    write(&ctx.out.join("tones.md"), &md);
}

/// Transfer function of each configuration on white noise with nothing to
/// cancel: magnitude (dB) and group delay (ms) at a few frequencies, from the
/// averaged cross-spectrum (Welch, 8192-point, Hann).
pub fn transfer(ctx: &Ctx) {
    use rustfft::{num_complex::Complex64, FftPlanner};
    let specs = ctx.specs(|_| true);
    let n = 10 * FS;
    let mut rng = dsp::Rng::new(77);
    let x: Vec<f32> = (0..n).map(|_| (rng.gauss() * 0.03) as f32).collect();
    let sc = Scene {
        name: "white".into(),
        far: vec![0.0; n],
        mic: x.clone(),
        near: x.clone(),
        echo: vec![0.0; n],
        noise: vec![0.0; n],
        hint_ms: 60,
        far_single: (0, 0),
        double_talk: (0, 0),
        near_single: (0, n),
        delay_change_at: None,
    };
    let nfft = 8192;
    let probe_hz = [60.0, 100.0, 150.0, 200.0, 300.0, 500.0, 1000.0, 2000.0, 4000.0, 7000.0, 7900.0, 8100.0, 10000.0, 15000.0, 20000.0];
    let mut md = String::from("| config |");
    for f in probe_hz {
        let _ = write!(md, " {f} Hz |");
    }
    md += "\n|---|";
    for _ in probe_hz {
        md += "---:|";
    }
    md += "\n";
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(nfft);
    let win: Vec<f64> = (0..nfft).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / nfft as f64).cos()).collect();
    for s in &specs {
        let y = process(s, &sc);
        let mut sxy = vec![Complex64::new(0.0, 0.0); nfft];
        let mut sxx = vec![0.0f64; nfft];
        let mut pos = FS; // skip the first second
        while pos + nfft <= n {
            let mut a: Vec<Complex64> = (0..nfft).map(|i| Complex64::new(x[pos + i] as f64 * win[i], 0.0)).collect();
            let mut b: Vec<Complex64> = (0..nfft).map(|i| Complex64::new(y[pos + i] as f64 * win[i], 0.0)).collect();
            fft.process(&mut a);
            fft.process(&mut b);
            for k in 0..nfft {
                sxy[k] += b[k] * a[k].conj();
                sxx[k] += a[k].norm_sqr();
            }
            pos += nfft / 2;
        }
        let h: Vec<Complex64> = (0..nfft).map(|k| sxy[k] / sxx[k]).collect();
        let _ = write!(md, "| {} |", s.name);
        for f in probe_hz {
            let k = (f * nfft as f64 / FS as f64).round() as usize;
            let mag = 20.0 * h[k].norm().log10();
            // Group delay from the phase slope over +-2 bins.
            let p1 = h[k - 2].arg();
            let p2 = h[k + 2].arg();
            let mut dp = p2 - p1;
            while dp > std::f64::consts::PI {
                dp -= 2.0 * std::f64::consts::PI;
            }
            while dp < -std::f64::consts::PI {
                dp += 2.0 * std::f64::consts::PI;
            }
            let gd = -dp / (2.0 * std::f64::consts::PI * 4.0 / nfft as f64) / FS as f64 * 1000.0;
            let _ = write!(md, " {mag:.1} dB / {gd:.1} ms |");
        }
        md.push('\n');
    }
    write(&ctx.out.join("transfer.md"), &md);
}

/// Same network? nnnoiseless against the Electron client's RNNoise WASM, both
/// called on the same consecutive 480-sample frames (tools/rnnoise-wasm.mjs --direct).
pub fn rnncheck(ctx: &Ctx) {
    let dir = ctx.out.join("external-direct/rnnoise-wasm");
    let specs = ctx.specs(|s| s.name == "nnnoiseless");
    let Some(spec) = specs.first() else { return };
    let mut md = String::from("| input | output RMS (dBFS) | nnnoiseless − WASM difference (dB re output) | max abs difference |\n|---|---:|---:|---:|\n");
    for sc in ns_scenes(&ctx.speech) {
        let f = dir.join(format!("{}.wav", sc.name));
        if !f.exists() {
            continue;
        }
        let w = sg::read_wav_f32(&f);
        let r = process(spec, &sc);
        let n = w.len().min(r.len());
        let d: Vec<f32> = (0..n).map(|i| r[i] - w[i]).collect();
        let maxd = d.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let _ = writeln!(md, "| {} | {:.1} | {:.1} | {:.2e} |", sc.name, dsp::rms_db(&w[..n]), dsp::rms_db(&d) - dsp::rms_db(&w[..n]), maxd);
    }
    write(&ctx.out.join("rnncheck.md"), &md);
}
