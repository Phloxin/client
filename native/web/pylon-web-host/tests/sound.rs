//! A page's sound at the client's mixer: whole, in step with its pictures, and nowhere else.

mod common;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use common::{Engine, Opened, SOON, document_spec, engine};
use pylon_voice_audio::program::{ProgramFeed, ProgramTap, program};
use pylon_web_host::{Frame, SurfaceSpec};

const RATE: f64 = 48_000.0;

/// Pulls the mix as an output device does, every 10 ms, and writes down when each sound begins.
struct Output {
    end: Arc<AtomicBool>,
    heard: Arc<Mutex<Heard>>,
}

#[derive(Default)]
struct Heard {
    /// When a sound began after 150 ms of silence.
    begins: Vec<Instant>,
    samples: Vec<f32>,
}

impl Output {
    fn start(mut tap: ProgramTap) -> Self {
        let (end, heard) = (Arc::new(AtomicBool::new(false)), Arc::default());
        let this = Self {
            end: Arc::clone(&end),
            heard: Arc::clone(&heard),
        };
        std::thread::spawn(move || {
            let mut next = Instant::now();
            let mut quiet = 0usize;
            while !end.load(Ordering::Relaxed) {
                let mut out = [0f32; 960];
                tap.mix_into(&mut out);
                let mut heard = heard.lock().unwrap();
                for (i, frame) in out.as_chunks::<2>().0.iter().enumerate() {
                    if frame[0].abs() > 0.05 {
                        if quiet > 7200 {
                            let into = Duration::from_secs_f64(i as f64 / RATE);
                            heard.begins.push(next + into);
                        }
                        quiet = 0;
                    } else {
                        quiet += 1;
                    }
                    heard.samples.push(frame[0]);
                }
                drop(heard);
                next += Duration::from_millis(10);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        this
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.end.store(true, Ordering::Relaxed);
    }
}

fn open(engine: &Engine, script: &str, feed: ProgramFeed) -> Opened {
    let spec = SurfaceSpec {
        sound: Some(feed),
        ..document_spec("", script)
    };
    engine.open(spec)
}

/// Watches the page for a time: when each flash of white began, as the client is given it.
fn flashes(page: &mut Opened, length: Duration) -> Vec<Instant> {
    let is_white = |frame: &Frame| common::pixel(frame, frame.width / 2, frame.height / 2)[1] > 128;
    let (began, mut white, mut flashes) = (Instant::now(), true, Vec::new());
    while began.elapsed() < length {
        if let Some(frame) = page.surface.take_frame() {
            let now = is_white(&frame);
            if now && !white {
                flashes.push(Instant::now());
            }
            white = now;
            page.surface.give_back(frame.pixels);
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    flashes
}

/// By how many milliseconds the sound comes after the picture, for each pair.
fn apart(flashes: &[Instant], begins: &[Instant]) -> Vec<f64> {
    let after = |from: Instant, to: Instant| {
        let later = to.saturating_duration_since(from).as_secs_f64();
        (later - from.saturating_duration_since(to).as_secs_f64()) * 1000.0
    };
    let nearest = |flash: &Instant| {
        let all = begins.iter().map(|begin| after(*flash, *begin));
        all.min_by(|a, b| a.abs().total_cmp(&b.abs()))
    };
    let pairs = flashes.iter().filter_map(nearest);
    pairs.filter(|apart| apart.abs() < 300.0).collect()
}

fn report(what: &str, page: &Opened, mut apart: Vec<f64>, least: usize) {
    apart.sort_by(f64::total_cmp);
    let figures = page.surface.figures();
    let delay = figures.sound_delay.as_secs_f64() * 1000.0;
    eprintln!(
        "{what}: sound after picture by {apart:.1?} ms; delay {delay:.1} ms; {:?}",
        figures.sound
    );
    assert!(apart.len() >= least, "{} pairs", apart.len());
    assert!(apart.iter().all(|ms| ms.abs() <= 45.0), "{apart:?}");
}

#[test]
fn a_video_is_heard_as_it_is_seen() {
    let Some(engine) = engine() else { return };
    let (feed, tap) = program();
    let output = Output::start(tap);
    // The video has a white picture and a tone at each whole second.
    let script = "pylonHost.onMessage = (_, film) => { const v = document.createElement('video');
          v.style.cssText = 'position:fixed;inset:0;width:100%;height:100%';
          v.src = URL.createObjectURL(new Blob([film], { type: 'video/webm' }));
          v.onplaying = () => say({ playing: 1 }); v.onended = () => say({ ended: 1 });
          document.body.append(v); v.play().catch((e) => say({ error: String(e) })) }; say({ ready: 1 })";
    let mut page = open(&engine, script, feed);
    page.said("ready");
    page.surface
        .post_document("", Some(include_bytes!("clap.webm")));
    page.said("playing");
    let flashes = flashes(&mut page, Duration::from_millis(8300));
    let begins = output.heard.lock().unwrap().begins.clone();
    report("a video", &page, apart(&flashes, &begins), 6);
}

#[test]
fn a_page_that_makes_both_itself_is_heard_as_it_is_seen() {
    let Some(engine) = engine() else { return };
    let (feed, tap) = program();
    let output = Output::start(tap);
    // The tone is asked for a while ahead. The page is told by its own clock when it is heard and
    // turns white then.
    let script = "const x = new AudioContext(); const gain = x.createGain(); gain.gain.value = 0.0001;
        const hum = x.createOscillator(); hum.connect(gain).connect(x.destination); hum.start();
        document.body.style.background = '#000'; let next = 0;
        const tick = () => { const t = x.getOutputTimestamp();
          const heard = t.contextTime + (performance.now() - t.performanceTime) / 1000;
          if (next && heard >= next - 0.004) { document.body.style.background = '#fff';
            setTimeout(() => document.body.style.background = '#000', 150); next = 0 }
          requestAnimationFrame(tick) }; tick();
        setInterval(() => { next = x.currentTime + 0.3; const o = x.createOscillator(); o.frequency.value = 1000;
          o.connect(x.destination); o.start(next); o.stop(next + 0.05) }, 700)";
    let mut page = open(&engine, script, feed);
    page.first_picture();
    let flashes = flashes(&mut page, Duration::from_secs(9));
    let begins = output.heard.lock().unwrap().begins.clone();
    report("a page", &page, apart(&flashes, &begins), 8);
}

#[test]
fn a_steady_tone_has_no_holes_and_goes_on_while_hidden() {
    let Some(engine) = engine() else { return };
    let (feed, tap) = program();
    let output = Output::start(tap);
    let script = "const x = new AudioContext(); const o = x.createOscillator(); const g = x.createGain();
        g.gain.value = 0.5; o.frequency.value = 480; o.connect(g).connect(x.destination); o.start();
        pylonHost.onMessage = () => { o.stop(); x.close(); say({ stopped: 1 }) }; say({ ready: 1 })";
    let mut page = open(&engine, script, feed);
    page.said("ready");
    let until = Instant::now() + SOON;
    while output.heard.lock().unwrap().begins.is_empty() {
        assert!(
            Instant::now() < until,
            "nothing is heard: {:?}",
            page.surface.figures()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    #[cfg(target_os = "linux")]
    nothing_plays_by_itself(&engine);
    std::thread::sleep(Duration::from_secs(2));
    page.surface.set_hidden(true);
    std::thread::sleep(Duration::from_secs(3));
    let samples = std::mem::take(&mut output.heard.lock().unwrap().samples);
    // A tone of 480 Hz comes back every 100 samples: any other step is a hole or a seam.
    let from = samples.iter().position(|s| s.abs() > 0.05).unwrap() + 4800;
    let tone = &samples[from..];
    let steps = tone
        .windows(101)
        .filter(|w| (w[0] - w[100]).abs() > 0.08)
        .count();
    let loudest = tone.iter().fold(0f32, |most, s| most.max(s.abs()));
    eprintln!(
        "{:.1} s of tone, {steps} samples out of step, {:?}",
        tone.len() as f64 / RATE,
        page.surface.figures().sound
    );
    assert!(
        tone.len() > 4 * 48_000 && (0.45..0.55).contains(&loudest),
        "{loudest}"
    );
    assert!(steps < 500, "{steps}");
    page.surface.post_document("", None);
    page.said("stopped");
    let until = Instant::now() + SOON;
    while !page.surface.figures().sound_delay.is_zero() {
        assert!(Instant::now() < until, "a silent page has no delay");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The sound server has no stream of any of the helper's processes.
#[cfg(target_os = "linux")]
fn nothing_plays_by_itself(engine: &Engine) {
    let Ok(listed) = std::process::Command::new("pw-cli")
        .args(["ls", "Client"])
        .output()
    else {
        return common::skipped("no pw-cli, so the sound server's clients were not looked at");
    };
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(
        listed.contains("client.name") || listed.contains("application.name"),
        "{listed}"
    );
    for pid in common::system::family(engine.host.helper_pid().unwrap()) {
        assert!(
            !listed.contains(&format!("\"{pid}\"")),
            "{pid} is a client of the sound server"
        );
    }
    let links = std::process::Command::new("pw-link")
        .arg("-l")
        .output()
        .unwrap();
    let links = String::from_utf8_lossy(&links.stdout).into_owned();
    eprintln!("the sound server's links while the page plays: {links:?}");
}
