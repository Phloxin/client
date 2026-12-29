//! What crosses between a page and the client: how much, how fast, and from whom.

mod common;

use std::time::{Duration, Instant, SystemTime};

use common::{SOON, engine, engine_with};
use pylon_web_host::{PageEvent, SurfaceEvent};
use serde_json::{Value, json};

/// A page's own process gives the object to the main frame alone, but it runs where pages run. So
/// this helper gives it to every frame, as a process that was taken over could.
#[test]
fn a_frame_that_got_hold_of_the_object_is_not_heard() {
    let Some(open) = std::env::var_os("PYLON_WEB_HELPER_OPEN") else {
        return common::skipped(
            "PYLON_WEB_HELPER_OPEN names no helper built with `bridge-everywhere`",
        );
    };
    let Some(engine) = engine_with(|config| config.helper = open.into()) else {
        return;
    };
    let inner = "<script>pylonHost.post('\\u0022from below\\u0022');\
                 parent.postMessage(typeof pylonHost.post, '*')</script>";
    let body = format!(
        r#"<script>const heard = []; addEventListener('message', (e) => heard.push(e.data))</script>
           <iframe sandbox="allow-scripts" srcdoc="{inner}"></iframe>
           <iframe src="data:text/html,{inner}"></iframe>"#
    );
    let script = "const look = setInterval(() => { if (heard.length === 2) { clearInterval(look); say({ heard }) } }, 20)";
    let mut page = engine.document(&body, script);
    assert_eq!(
        page.said("heard"),
        json!(["function", "function"]),
        "each has it"
    );
    std::thread::sleep(Duration::from_millis(500));
    for event in page.told() {
        assert!(!matches!(event, SurfaceEvent::Page(_)), "{event:?}");
    }
}

/// A frame in a closed shadow tree is in no list of the page's frames, so nothing beside it can
/// speak to it.
#[test]
fn a_frame_in_a_shadow_tree_is_not_found_from_beside_it() {
    let Some(engine) = engine() else { return };
    let beside = "<script>onmessage = () => { let sent = 0;\
          for (let i = 0; i < parent.length; i++) if (parent.frames[i] !== window) { parent.frames[i].postMessage('hello', '*'); sent++ }\
          parent.postMessage({ sent }, '*') }</script>";
    let ear = "<script>onmessage = (e) => parent.postMessage({ heard: e.data }, '*')</script>";
    let body = format!(
        r#"<div id=d></div><iframe id=b sandbox="allow-scripts" srcdoc="{beside}"></iframe>"#
    );
    for (place, found) in [("d", 1), ("d.attachShadow({ mode: 'closed' })", 0)] {
        let script = format!(
            "const v = document.createElement('iframe'); v.srcdoc = `{}`; v.sandbox = 'allow-scripts';
             let heard = 0, sent = null; addEventListener('message', (e) => {{
               if (e.data.heard) heard++; if (e.data.sent !== undefined) sent = e.data.sent }});
             v.onload = () => {{ setTimeout(() => b.contentWindow.postMessage(1, '*'), 300);
               setTimeout(() => say({{ found: [sent, heard] }}), 900) }}; {place}.append(v)",
            ear.replace("</", "<\\/")
        );
        let mut page = engine.document(&body, &script);
        assert_eq!(page.said("found"), json!([found, found]), "{place}");
    }
}

#[test]
fn nine_mebibytes_cross_and_more_does_not() {
    let Some(engine) = engine() else { return };
    let script = "pylonHost.onMessage = (json, buffer) => {
          if (buffer) return say({ got: buffer.byteLength, last: new Uint8Array(buffer).at(-1) })
          const size = JSON.parse(json)
          try { say({ sized: size }, new Uint8Array(size).fill(7).buffer) } catch (e) { say({ refused: size }) }
        }; say({ ready: 1 })";
    let mut page = engine.document("", script);
    page.said("ready");
    const LIMIT: usize = 9 * 1024 * 1024;
    let near = LIMIT - 4096;
    page.surface.post_document("0", Some(&vec![9; near]));
    let (got, _) = page.said_with_bytes("got");
    assert_eq!(got, near);
    page.surface.post_document(&near.to_string(), None);
    let (size, bytes) = page.said_with_bytes("sized");
    assert_eq!((size, bytes.unwrap()), (json!(near), vec![7; near]));
    // One that is too large goes neither way, and does no harm to what comes after it.
    page.surface.post_document("0", Some(&vec![9; LIMIT + 1]));
    page.surface.post_document(&(LIMIT + 1).to_string(), None);
    assert_eq!(page.said("refused"), json!(LIMIT + 1));
    page.surface.post_document("0", Some(&[3]));
    assert_eq!(page.said("got"), 1);
}

/// The way of a datagram: the client, the page, the frame a bundle runs in, and back.
#[test]
fn a_datagram_takes_little_time() {
    let Some(engine) = engine() else { return };
    let inner = "<script>onmessage = (e) => { const at = performance.timeOrigin + performance.now();\
                 e.data.at = at; parent.postMessage(e.data, '*') }</script>";
    let body = format!(r#"<iframe id=f sandbox="allow-scripts" srcdoc="{inner}"></iframe>"#);
    // Something moves all the while, as in a game.
    let script = "pylonHost.onMessage = (json, buffer) => f.contentWindow.postMessage({ id: JSON.parse(json), data: new Uint8Array(buffer) }, '*');
        addEventListener('message', (e) => say({ back: e.data.id, at: e.data.at }, e.data.data.slice().buffer));
        const tick = (t) => { document.body.style.background = `hsl(${t / 10} 50% 50%)`; requestAnimationFrame(tick) }; tick(0);
        f.onload = () => say({ ready: 1 })";
    let mut page = engine.document(&body, script);
    page.said("ready");
    page.first_picture();
    let payload = vec![42u8; 1024];
    let now = || {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        since.unwrap().as_secs_f64() * 1000.0
    };
    let (mut there, mut back) = (Vec::new(), Vec::new());
    const COUNT: usize = 2000;
    for id in 0..COUNT {
        let sent = now();
        page.surface.post_document(&id.to_string(), Some(&payload));
        let (at, bytes) = page.wait("the datagram", SOON, |event| {
            let SurfaceEvent::Page(PageEvent::Document { json, bytes }) = event else {
                return None;
            };
            let said: Value = serde_json::from_str(json).unwrap();
            (said["back"] == id).then(|| (said["at"].as_f64().unwrap(), bytes.clone()))
        });
        let heard = now();
        assert_eq!(bytes.as_ref(), Some(&payload));
        there.push(at - sent);
        back.push(heard - at);
        // As often as a pointer is told of, at moments that have nothing to do with the pictures.
        std::thread::sleep(Duration::from_micros(3000 + (id as u64 * 7919) % 3000));
    }
    let of = |times: &mut Vec<f64>, part: f64| {
        times.sort_by(f64::total_cmp);
        times[(times.len() as f64 * part) as usize]
    };
    let mut worst = 0f64;
    for (name, times) in [("to the bundle", &mut there), ("to the client", &mut back)] {
        let (half, most) = (of(times, 0.5), of(times, 0.99));
        eprintln!(
            "1 KiB {name}: p50 {half:.2} ms, p99 {most:.2} ms, max {:.2} ms",
            times[COUNT - 1]
        );
        worst = worst.max(most);
    }
    // The aim is 5. A test on a busy machine is only to say when something is quite wrong.
    assert!(worst < 25.0, "{worst}");
}

/// Two pages at once, each with a picture of its own all the time, and other sizes in between.
#[test]
fn no_picture_is_ever_wrong() {
    let Some(engine) = engine() else { return };
    let seconds = std::env::var("PYLON_WEB_SOAK_SECONDS").ok();
    let seconds = seconds.map_or(10, |seconds| seconds.parse().unwrap());
    // Parts of it change alone, others together, and a corner is marked so that a size shows.
    let body = "<style>i { position: fixed; width: 6px; height: 6px; right: 0; bottom: 0; background: #0f0 }
        div { position: absolute; width: 60px; height: 40px }</style><canvas id=c width=300 height=200></canvas>
        <div id=a></div><div id=b></div><i></i>";
    let script = "const x = c.getContext('2d'); let n = 0;
        const tick = () => { n++;
          a.style.cssText = `left:${n * 7 % 300}px;top:${n * 3 % 200}px;background:hsl(${n * 11} 90% 50%)`;
          if (n % 3 === 0) b.style.cssText = `left:${n * 5 % 300}px;top:${n * 9 % 200}px;background:hsl(${n * 17} 90% 50%)`;
          x.fillStyle = `hsl(${n * 23} 80% 50%)`; x.fillRect(n * 13 % 300, n * 29 % 200, 40, 30);
          if (n % 50 === 0) document.body.style.background = `hsl(${n} 60% 70%)`;
          requestAnimationFrame(tick) }; tick()";
    let mut pages = [engine.document(body, script), engine.document(body, script)];
    let began = Instant::now();
    let sizes = [
        (400, 300, 1.0),
        (640, 360, 1.5),
        (430, 242, 1.25),
        (1280, 720, 1.0),
        (333, 251, 2.0),
    ];
    let (mut turn, mut resized, mut shown, mut cut) = (0usize, 0u64, 0u64, 0u64);
    let mut next_size = Duration::from_millis(700);
    while began.elapsed() < Duration::from_secs(seconds) {
        for page in &mut pages {
            if let Some(frame) = page.surface.take_frame() {
                shown += 1;
                let wanted = common::pixel(&frame, frame.width - 2, frame.height - 2);
                cut += u64::from(wanted != [0, 255, 0, 255]);
                page.surface.give_back(frame.pixels);
            }
            page.told();
        }
        if began.elapsed() > next_size {
            turn += 1;
            let (width, height, scale) = sizes[turn / 2 % sizes.len()];
            assert!(pages[turn % 2].surface.resize(width, height, scale));
            resized += 1;
            next_size += Duration::from_millis(400 + (turn as u64 * 7919) % 900);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for page in &pages {
        let figures = page.surface.figures();
        eprintln!("{figures:?}");
        assert_eq!(figures.wrong, 0);
        assert!(figures.shown > seconds * 40);
    }
    eprintln!(
        "{seconds} s: {shown} pictures shown, {resized} other sizes, {cut} without their corner"
    );
    assert_eq!(cut, 0);
}
