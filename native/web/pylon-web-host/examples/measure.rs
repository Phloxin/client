//! What a page costs: `measure start` and `measure run <width> <height> <seconds>`, with the helper
//! in `PYLON_WEB_HELPER`. On Linux inside a rig, as the tests with the real engine are.

#[path = "../tests/common/system.rs"]
mod system;

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use pylon_activities_bundles::{PlayerChoice, UiMessage, theme_vars};
use pylon_web_host::{HostConfig, Page, PageEvent, Surface, SurfaceEvent, SurfaceSpec, WebHost};

/// Half of the picture new every time, as a video over a page is, and a dot that says so.
const BUSY: &str = "<!doctype html><body style='margin:0;overflow:hidden;background:#123'>
    <canvas id=c style='position:fixed;inset:0;width:100%;height:100%'></canvas><script>
    const x = c.getContext('2d'); let n = 0;
    const tick = () => { n++; if (c.width !== innerWidth) { c.width = innerWidth; c.height = innerHeight }
      const w = c.width, h = c.height; for (let i = 0; i < 12; i++) {
        x.fillStyle = `hsl(${n * 3 + i * 30} 70% 50%)`; x.fillRect(w * i / 24 + n % 40, h * .1, w / 24, h * .8) }
      requestAnimationFrame(tick) }; tick()</script>";

fn host() -> WebHost {
    let helper = std::env::var_os("PYLON_WEB_HELPER").expect("PYLON_WEB_HELPER");
    let mut config = HostConfig::new(helper.into());
    config.log = std::env::var_os("PYLON_WEB_LOG").map(Into::into);
    WebHost::new(config, |_| {})
}

struct Times {
    picture: Duration,
    ready: Option<Duration>,
}

fn activity() -> Page {
    Page::Activity {
        activity_id: "chess".to_owned(),
        theme: theme_vars(|_| "#234".to_owned()),
        player: PlayerChoice::default(),
    }
}

/// From asking for the page to its first picture, and to its bundle's first word.
fn open(host: &WebHost, page: Page, wait_for_bundle: bool) -> (Surface, Times) {
    let (tell, told) = mpsc::channel();
    let began = Instant::now();
    let spec = SurfaceSpec::new(page, 1000, 700, 1.0);
    let surface = host.open(spec, move |event| {
        let _ = tell.send((event, began.elapsed()));
    });
    let surface = surface.expect("a page");
    let (mut picture, mut ready) = (None, None);
    while picture.is_none() || (wait_for_bundle && ready.is_none()) {
        let (event, at) = told
            .recv_timeout(Duration::from_secs(40))
            .expect("an event");
        match event {
            SurfaceEvent::FrameReady => picture = picture.or(Some(at)),
            SurfaceEvent::Page(PageEvent::Bundle(UiMessage::Ready)) => ready = Some(at),
            SurfaceEvent::Stopped(why) => panic!("{why:?}"),
            _ => {}
        }
    }
    let picture = picture.expect("waited for");
    (surface, Times { picture, ready })
}

fn start() {
    println!(
        "| run | cold: first picture | cold: bundle ready | started early: first picture | started early: bundle ready | second page: first picture |"
    );
    println!("|---|---|---|---|---|---|");
    let ms = |time: Duration| format!("{:.0} ms", time.as_secs_f64() * 1000.0);
    for run in 1..=6 {
        let cold = host();
        let (surface, first) = open(&cold, activity(), true);
        let (second, next) = open(&cold, activity(), true);
        drop((surface, second, cold));
        std::thread::sleep(Duration::from_secs(2));
        let warm = host();
        warm.warm_up();
        std::thread::sleep(Duration::from_secs(4));
        let (surface, early) = open(&warm, activity(), true);
        drop((surface, warm));
        std::thread::sleep(Duration::from_secs(2));
        println!(
            "| {run} | {} | {} | {} | {} | {} |",
            ms(first.picture),
            ms(first.ready.unwrap_or_default()),
            ms(early.picture),
            ms(early.ready.unwrap_or_default()),
            ms(next.picture),
        );
    }
}

struct Costs {
    host: Duration,
    helper: Duration,
}

fn costs(root: u32) -> Costs {
    Costs {
        host: system::used(std::process::id()),
        helper: system::family(root).into_iter().map(system::used).sum(),
    }
}

fn memory(what: &str, root: u32) {
    let all = system::family(root);
    let total: u64 = all.iter().map(|pid| system::private(*pid)).sum();
    println!(
        "{what}: {} MB private in {} processes of the helper",
        total / 1_000_000,
        all.len()
    );
}

fn run(width: u32, height: u32, length: Duration) {
    let host = host();
    host.warm_up();
    std::thread::sleep(Duration::from_secs(5));
    let root = host.helper_pid().expect("the helper runs");
    memory("no page", root);
    let measure = |surface: Option<&Surface>, what: &str| {
        let taken = surface.map(Surface::figures);
        let before = costs(root);
        let began = Instant::now();
        let mut most = Duration::ZERO;
        let mut last = Instant::now();
        while began.elapsed() < length {
            if let Some(frame) = surface.and_then(Surface::take_frame) {
                most = most.max(last.elapsed());
                last = Instant::now();
                surface.expect("it gave one").give_back(frame.pixels);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let (after, seconds) = (costs(root), began.elapsed().as_secs_f64());
        let part = |a: Duration, b: Duration| (a - b).as_secs_f64() / seconds * 100.0;
        println!(
            "{what}: host {:.1} % of a core, helper {:.1} %",
            part(after.host, before.host),
            part(after.helper, before.helper)
        );
        if let (Some(before), Some(now)) = (taken, surface.map(Surface::figures)) {
            let painted = now.painted - before.painted;
            let each =
                |a: Duration, b: Duration| (a - b).as_secs_f64() * 1e6 / painted.max(1) as f64;
            println!(
                "  {:.1} pictures/s made, {:.1}/s shown; lost: {} overwritten, {} passed over, {} outdated; \
                 copy in {:.0} us, out {:.0} us; longest gap {:.0} ms",
                painted as f64 / seconds,
                (now.shown - before.shown) as f64 / seconds,
                now.overwritten - before.overwritten,
                now.passed_over - before.passed_over,
                now.outdated - before.outdated,
                each(now.copy_in, before.copy_in),
                each(now.copy_out, before.copy_out),
                most.as_secs_f64() * 1000.0,
            );
        }
    };
    measure(None, "no page");
    let spec = SurfaceSpec::new(Page::Document(BUSY.to_owned()), width, height, 1.0);
    let surface = host.open(spec, |_| {}).expect("a page");
    std::thread::sleep(Duration::from_secs(3));
    measure(Some(&surface), &format!("{width}x{height} at 60"));
    memory("playing", root);
    surface.set_hidden(true);
    std::thread::sleep(Duration::from_secs(1));
    measure(Some(&surface), "the same, hidden");
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize| arguments.get(at).and_then(|n| n.parse().ok());
    match arguments.first().map(String::as_str) {
        Some("start") => start(),
        Some("run") => {
            let seconds = Duration::from_secs(number(3).unwrap_or(10));
            let width = number(1).unwrap_or(430) as u32;
            run(width, number(2).unwrap_or(242) as u32, seconds);
        }
        _ => eprintln!("measure start | measure run <width> <height> <seconds>"),
    }
}
