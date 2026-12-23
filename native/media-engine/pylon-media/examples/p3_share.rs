// A share's encoders without a screen and without the transport, fed with the test pattern:
//   cargo run --release --features capture --example p3_share -- \
//     encoder=hardware|software from=gpu|memory codec=h264|h264high|av1 width=1920 height=1080 \
//     fps=60 frames=600 bitrate=8000000 kind=screen|stress out=p.h264 csv=p.csv
// `from=gpu` has the pattern as DMA-BUFs or on Windows as textures, `from=memory` as pictures in
// memory: the encoder on the GPU takes both, and so does the one on the CPU on Windows, where it reads
// textures back; on Linux it takes the second only. On Windows PYLON_MEDIA_ADAPTER picks the adapter,
// PYLON_MEDIA_AMF lets AMD's encoder be used, and with PYLON_MEDIA_ENCODE_TIMING=1 the stages of a
// frame are logged once a second. Prints the codecs the machine encodes with
// each encoder and what a frame took in milliseconds, writes the stream and one CSV line per frame
// (frame,bytes,key,encode_ms). With only the feature `encode` there is no `encoder=hardware`.

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
use std::{collections::HashMap, io::Write, time::Instant};

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
use pylon_media::video::share::HardwareShare;
#[cfg(all(target_os = "windows", feature = "encode"))]
use pylon_media::video::share::ShareDevice;
#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
use pylon_media::{
    SourceControl, VideoCodec,
    video::{
        EncoderChoice, EncoderConfig, FrameEncoder, FrameProducer, PatternKind, Produced,
        share::{ShareFrame, SoftwareShare},
        share_codecs,
        software::MemoryPattern,
    },
};

#[cfg(not(all(any(target_os = "linux", target_os = "windows"), feature = "encode")))]
fn main() {
    eprintln!("p3_share runs on Linux and Windows only, with the feature `encode` or `capture`");
    std::process::exit(2);
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
fn main() {
    let args: HashMap<String, String> = std::env::args().skip(1).filter_map(|a| a.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned()))).collect();
    let get = |k: &str, d: &str| args.get(k).cloned().unwrap_or_else(|| d.to_owned());
    let num = |k: &str, d: &str| get(k, d).parse::<u64>().expect(k);
    let (width, height, fps) = (num("width", "1920") as u32, num("height", "1080") as u32, num("fps", "60") as u32);
    let (frames, bitrate) = (num("frames", "600"), num("bitrate", "8000000"));
    let kind = if get("kind", "screen") == "stress" { PatternKind::Stress } else { PatternKind::Screen };
    let codec = match get("codec", "h264high").as_str() {
        "h264" => VideoCodec::H264,
        "h264high" => VideoCodec::H264High,
        "av1" => VideoCodec::Av1,
        other => panic!("codec is h264, h264high or av1, not {other}"),
    };
    let config = EncoderConfig { width, height, fps, start_bitrate: bitrate, filler: false };
    tracing_subscriber::fmt().with_writer(std::io::stderr).with_ansi(false).init();
    println!("software: {:?}", share_codecs(EncoderChoice::Software));
    #[cfg(target_os = "windows")]
    let device = ShareDevice::open().expect("an adapter");
    #[cfg(target_os = "windows")]
    println!("on {}", device.adapter());

    let control = SourceControl::default();
    #[cfg(target_os = "linux")]
    let on_gpu = || pylon_media::video::PatternProducer::new(width, height, fps, false, kind);
    #[cfg(target_os = "windows")]
    let on_gpu = || device.pattern(width, height, fps, false, kind);
    #[cfg(target_os = "linux")]
    let wrap = ShareFrame::DmaBuf;
    #[cfg(target_os = "windows")]
    let wrap = ShareFrame::Texture;
    let mut gpu = (get("from", "memory") == "gpu").then(|| on_gpu().expect("the pattern on the GPU"));
    let mut memory = MemoryPattern::new(width, height, fps, false, kind).expect("the pattern in memory");
    let mut next = || {
        let produced = match &mut gpu {
            Some(gpu) => gpu.next_frame(&control, Instant::now()).map(|frame| wrapped(frame, wrap)),
            None => memory.next_frame(&control, Instant::now()).map(|frame| wrapped(frame, ShareFrame::Memory)),
        };
        produced.expect("a frame").expect("the pattern does not end")
    };
    #[cfg(target_os = "linux")]
    let software = || SoftwareShare::new(config, codec);
    #[cfg(target_os = "windows")]
    let software = || SoftwareShare::new(config, &device, codec);
    #[cfg(target_os = "linux")]
    let hardware = || HardwareShare::new(config, codec);
    #[cfg(target_os = "windows")]
    let hardware = || HardwareShare::new(config, &device, (width, height), codec);
    match get("encoder", "software").as_str() {
        "software" => run(software().expect("the encoder"), &mut next, frames, bitrate, &get("out", ""), &get("csv", "")),
        "hardware" => {
            println!("hardware: {:?}", share_codecs(EncoderChoice::Hardware));
            run(hardware().expect("the encoder"), &mut next, frames, bitrate, &get("out", ""), &get("csv", ""))
        }
        #[cfg(target_os = "linux")]
        "nvenc" => run(HardwareShare::nvenc(config, codec).expect("the encoder"), &mut next, frames, bitrate, &get("out", ""), &get("csv", "")),
        other => panic!("no encoder {other} in this build"),
    }
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
fn wrapped<F>(produced: Produced<F>, wrap: impl Fn(F) -> ShareFrame) -> Option<ShareFrame> {
    match produced {
        Produced::Frame(frame) => Some(wrap(frame)),
        _ => None,
    }
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "encode"))]
fn run(mut encoder: impl FrameEncoder<Frame = ShareFrame>, next: &mut dyn FnMut() -> ShareFrame, frames: u64, bitrate: u64, out: &str, csv: &str) {
    let mut out = (!out.is_empty()).then(|| std::fs::File::create(out).expect("out"));
    let mut csv = (!csv.is_empty()).then(|| std::fs::File::create(csv).expect("csv"));
    if let Some(csv) = &mut csv {
        writeln!(csv, "frame,bytes,key,encode_ms").expect("csv");
    }
    let (mut times, mut bytes, mut keys) = (Vec::new(), 0, 0);
    let began = Instant::now();
    for n in 0..frames {
        let frame = next();
        let start = Instant::now();
        let packet = encoder.encode(&frame, bitrate, 1, n == 0).expect("encode");
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        times.push(ms);
        bytes += packet.data.len();
        keys += u64::from(packet.key);
        if let Some(out) = &mut out {
            out.write_all(&packet.data).expect("out");
        }
        if let Some(csv) = &mut csv {
            writeln!(csv, "{n},{},{},{ms:.3}", packet.data.len(), u8::from(packet.key)).expect("csv");
        }
    }
    let seconds = began.elapsed().as_secs_f64();
    times.sort_by(f64::total_cmp);
    let at = |share: f64| times[((times.len() - 1) as f64 * share) as usize];
    println!("{:?} at {:?}: {frames} frames in {seconds:.2} s, {keys} key frames, {:.2} Mbps", encoder.info(), encoder.running_size(), bytes as f64 * 8.0 / seconds / 1e6);
    println!("a frame in ms: median {:.2}, p95 {:.2}, p99 {:.2}, most {:.2}", at(0.5), at(0.95), at(0.99), at(1.0));
}
