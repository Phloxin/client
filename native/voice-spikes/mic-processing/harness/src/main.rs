//! micspike [suites...] [--data DIR] [--out DIR] [--only a,b] [--threads N] [--reps N]
//! suites: probe calib aec ns agc cost export-ns listen all (default: all)
use mic_spike::suites::{self, Ctx};
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut data = root.join("data/speech");
    let mut out = root.join("out");
    let mut only = Vec::new();
    let mut threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut reps = 3;
    let mut wanted = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--data" => data = PathBuf::from(args.next().unwrap()),
            "--out" => out = PathBuf::from(args.next().unwrap()),
            "--only" => only = args.next().unwrap().split(',').map(String::from).collect(),
            "--threads" => threads = args.next().unwrap().parse().unwrap(),
            "--reps" => reps = args.next().unwrap().parse().unwrap(),
            s => wanted.push(s.to_string()),
        }
    }
    if wanted.is_empty() || wanted.iter().any(|w| w == "all") {
        wanted = ["probe", "calib", "aec", "ns", "agc", "cost"].map(String::from).to_vec();
    }
    std::fs::create_dir_all(&out).unwrap();
    let ctx = Ctx {
        speech: mic_spike::signals::load_speech(&data),
        out,
        only,
        threads,
        lags: Default::default(),
    };
    for w in wanted {
        let t = std::time::Instant::now();
        match w.as_str() {
            "probe" => suites::probe(&ctx),
            "calib" => suites::calib(&ctx),
            "aec" => {
                suites::aec(&ctx);
            }
            "ns" => {
                suites::ns(&ctx);
            }
            "agc" => suites::agc(&ctx),
            "cost" => suites::cost(&ctx, reps),
            "export-ns" => suites::export_ns(&ctx),
            "listen" => suites::listen(&ctx),
            "bandlag" => suites::bandlag(&ctx),
            "tones" => suites::tones(&ctx),
            "transfer" => suites::transfer(&ctx),
            "rnncheck" => suites::rnncheck(&ctx),
            other => panic!("unknown suite {other}"),
        }
        eprintln!("{w}: {:.1} s", t.elapsed().as_secs_f64());
    }
}
