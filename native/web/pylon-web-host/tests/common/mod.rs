//! For the tests with the real helper and the real browser engine.
//!
//! They need the helper's program in `PYLON_WEB_HELPER`, and on Linux a private sound server and a
//! headless Wayland compositor around them, so that nothing reaches the desktop. Without those each
//! test says `skipped:` and passes.
#![allow(dead_code)]

pub mod system;

use std::{
    io::Write,
    path::PathBuf,
    sync::{Mutex, MutexGuard, mpsc},
    time::{Duration, Instant},
};

use pylon_web_host::{
    Frame, HostConfig, Page, PageEvent, Surface, SurfaceEvent, SurfaceSpec, WebHost,
};
use serde_json::Value;

pub const SOON: Duration = Duration::from_secs(15);

/// Says why a test checks nothing, where cargo does not keep it back.
pub fn skipped(why: &str) {
    let _ = writeln!(std::io::stderr(), "skipped: {why}");
}

pub fn helper() -> Option<PathBuf> {
    let Some(helper) = std::env::var_os("PYLON_WEB_HELPER") else {
        skipped("PYLON_WEB_HELPER names no web helper, so the browser engine was not run");
        return None;
    };
    #[cfg(target_os = "linux")]
    {
        let private = std::env::var("PYLON_E2E_PRIVATE_SOUND").unwrap_or_default();
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        if private.is_empty() || private != runtime || std::env::var_os("DISPLAY").is_some() {
            skipped("not inside a private rig, so the browser engine was not run");
            return None;
        }
    }
    Some(helper.into())
}

/// One helper at a time: they are measured, and each takes a few hundred megabytes.
static ONE: Mutex<()> = Mutex::new(());

pub struct Engine {
    pub host: WebHost,
    _one: MutexGuard<'static, ()>,
}

pub fn engine() -> Option<Engine> {
    engine_with(|_| {})
}

pub fn engine_with(change: impl FnOnce(&mut HostConfig)) -> Option<Engine> {
    let one = ONE.lock().unwrap_or_else(|broken| broken.into_inner());
    let mut config = HostConfig::new(helper()?);
    config.log = std::env::var_os("PYLON_WEB_LOG").map(Into::into);
    change(&mut config);
    Some(Engine {
        host: WebHost::new(config, |_| {}),
        _one: one,
    })
}

/// A page that is open, and what it has told.
pub struct Opened {
    pub surface: Surface,
    pub events: mpsc::Receiver<SurfaceEvent>,
    /// Told and not asked for yet.
    kept: Vec<SurfaceEvent>,
}

impl Engine {
    pub fn open(&self, spec: SurfaceSpec) -> Opened {
        let (tell, events) = mpsc::channel();
        let surface = self.host.open(spec, move |event| {
            let _ = tell.send(event);
        });
        Opened {
            surface: surface.unwrap(),
            events,
            kept: Vec::new(),
        }
    }

    /// A page of the test's own: `script` runs in it, with `say(value)` to post.
    pub fn document(&self, body: &str, script: &str) -> Opened {
        self.open(document_spec(body, script))
    }
}

pub fn document_spec(body: &str, script: &str) -> SurfaceSpec {
    let page = Page::Document(document(body, script));
    let mut spec = SurfaceSpec::new(page, 400, 300, 1.0);
    spec.check_pictures = true;
    spec
}

pub fn document(body: &str, script: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><style>
        html, body {{ margin: 0; height: 100%; overflow: hidden; background: #fff }}
        </style></head><body>{body}<script>
        const say = (value, buffer) => pylonHost.post(JSON.stringify(value), buffer)
        addEventListener('error', (e) => say({{ error: String(e.message) }}))
        {script}
        </script></body></html>"#
    )
}

impl Opened {
    /// The first event `wanted` takes, now or soon. Others are kept for later questions.
    pub fn wait<T>(
        &mut self,
        what: &str,
        most: Duration,
        mut wanted: impl FnMut(&SurfaceEvent) -> Option<T>,
    ) -> T {
        for at in 0..self.kept.len() {
            if let Some(found) = wanted(&self.kept[at]) {
                self.kept.remove(at);
                return found;
            }
        }
        let until = Instant::now() + most;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(event) = self.events.recv_timeout(left) else {
                let tail = self.kept.iter().rev().take(20).collect::<Vec<_>>();
                panic!("no {what}; what came last: {tail:#?}");
            };
            if let Some(found) = wanted(&event) {
                return found;
            }
            if event != SurfaceEvent::FrameReady {
                self.kept.push(event);
            }
        }
    }

    /// Everything told so far and not asked for.
    pub fn told(&mut self) -> Vec<SurfaceEvent> {
        self.kept.extend(self.events.try_iter());
        std::mem::take(&mut self.kept)
    }

    /// What a document of the test's own said next that has this field: the field.
    pub fn said(&mut self, field: &str) -> Value {
        self.said_with_bytes(field).0
    }

    pub fn said_with_bytes(&mut self, field: &str) -> (Value, Option<Vec<u8>>) {
        self.wait(&format!("message with {field}"), SOON, |event| {
            let SurfaceEvent::Page(PageEvent::Document { json, bytes }) = event else {
                return None;
            };
            let mut value: Value = serde_json::from_str(json).unwrap();
            let field = value.get_mut(field)?.take();
            Some((field, bytes.clone()))
        })
    }

    /// The next picture that `good` takes.
    pub fn picture(&mut self, what: &str, mut good: impl FnMut(&Frame) -> bool) -> Frame {
        let until = Instant::now() + SOON;
        let mut last = None;
        loop {
            if let Some(frame) = self.surface.take_frame() {
                if good(&frame) {
                    return frame;
                }
                last = Some(frame);
            }
            assert!(
                Instant::now() < until,
                "no picture with {what}; the last was {:?}, its first pixel {:?}; {:?}",
                last.as_ref().map(|f| (f.width, f.height)),
                last.as_ref().map(|f| f.pixels[..4].to_vec()),
                self.surface.figures(),
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn first_picture(&mut self) -> Frame {
        self.picture("anything", |_| true)
    }
}

/// Blue, green, red and alpha of one pixel.
pub fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
    let at = (y as usize * frame.width as usize + x as usize) * 4;
    frame.pixels[at..at + 4].try_into().unwrap()
}

/// A key down and up.
pub fn press(surface: &Surface, key: pylon_web_host::Key) {
    let up = pylon_web_host::Key {
        down: false,
        ..key.clone()
    };
    assert_eq!(surface.key(key), None);
    assert_eq!(surface.key(up), None);
}

/// Down at the first point, along the others, up at the last.
pub fn stroke(
    surface: &Surface,
    kind: pylon_web_host::PointerKind,
    pressure: Option<f32>,
    points: &[(f32, f32)],
) {
    use pylon_web_host::{Button, Buttons, Modifiers, Pointer, PointerAction, PointerKind};
    let (button, clicks) = (Button::Left, 1);
    let mut left = false;
    let mut at = |action, (x, y): (f32, f32)| {
        match action {
            PointerAction::Down { .. } => left = true,
            PointerAction::Up { .. } => left = false,
            _ => {}
        }
        surface.pointer(Pointer {
            kind,
            action,
            x,
            y,
            buttons: Buttons {
                left,
                ..Default::default()
            },
            modifiers: Modifiers::default(),
            pressure: pressure.filter(|_| left),
        });
        std::thread::sleep(Duration::from_millis(8));
    };
    if !matches!(kind, PointerKind::Touch { .. }) {
        at(PointerAction::Move, points[0]);
    }
    at(PointerAction::Down { button, clicks }, points[0]);
    for point in &points[1..] {
        at(PointerAction::Move, *point);
    }
    at(
        PointerAction::Up { button, clicks },
        points[points.len() - 1],
    );
}

/// The picture as a file any viewer opens, to look at.
pub fn save(frame: &Frame, path: &std::path::Path) {
    let mut file = format!("P6 {} {} 255\n", frame.width, frame.height).into_bytes();
    for pixel in frame.pixels.as_chunks::<4>().0 {
        file.extend([pixel[2], pixel[1], pixel[0]]);
    }
    std::fs::write(path.with_extension("ppm"), file).unwrap();
}
