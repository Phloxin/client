//! Pages in the real browser engine: how they are drawn, what may reach the client, and what a page
//! cannot do.

mod common;

use std::time::Duration;

use common::{SOON, document, document_spec, engine, pixel, system};
use pylon_web_host::{HelperState, Page, Stopped, SurfaceEvent, SurfaceSpec};
use serde_json::json;

const RED: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];

#[test]
fn a_page_is_drawn_whole_at_every_size_and_scale() {
    let Some(engine) = engine() else { return };
    // Red, with a green dot in the last corner: a picture that is cut or stretched lacks it.
    let body = "<style>body { background: #f00 } i { position: fixed; right: 0; bottom: 0; \
                width: 4px; height: 4px; background: #0f0 }</style><i></i>";
    let mut page = engine.document(body, "");
    let sizes = [
        (400, 300, 1.0),
        (400, 300, 2.0),
        (401, 301, 1.25),
        (333, 777, 1.5),
        (430, 242, 1.1),
        (1279, 719, 1.3333),
        (1920, 1080, 1.0),
        (2560, 1440, 1.0),
        (2560, 1440, 1.5),
        (1, 1, 1.0),
        (97, 53, 1.75),
        (3000, 200, 1.0),
    ];
    for (width, height, scale) in sizes {
        assert!(page.surface.resize(width, height, scale));
        let what = format!("{width}x{height} at {scale}");
        let frame = page.picture(&what, |frame| {
            pixel(frame, frame.width - 1, frame.height - 1) == GREEN
        });
        assert_eq!(frame.view, (width, height), "{what}");
        if width > 10 {
            assert_eq!(pixel(&frame, 0, 0), RED, "{what}");
        }
        assert!(frame.width * frame.height <= 1920 * 1080);
        if width * height <= 1920 * 1080 / 4 {
            let side = |css: u32| (css as f32 * scale).ceil() as u32;
            assert_eq!((frame.width, frame.height), (side(width), side(height)));
        }
    }
    let figures = page.surface.figures();
    assert_eq!(figures.wrong, 0, "{figures:?}");
}

#[test]
fn only_the_page_itself_has_the_object_that_reaches_the_client() {
    let Some(engine) = engine() else { return };
    // One frame as a bundle is run, and one of another origin that may do all a frame can.
    let inner = "<script>let reach; try { reach = typeof parent.pylonHost } catch (e) { reach = e.name }\
                 try { parent.pylonHost.post('\\u0022from below\\u0022') } catch {}\
                 let own = typeof window.pylonHost;\
                 try { window.pylonHost.post('\\u0022from inside\\u0022') } catch {}\
                 parent.postMessage({ own, reach, origin }, '*')</script>";
    let body = format!(
        r#"<iframe sandbox="allow-scripts" srcdoc="{inner}"></iframe>
           <iframe src="data:text/html,{inner}"></iframe>"#
    );
    let script = "const heard = []; addEventListener('message', (e) => { heard.push(e.data);
                  if (heard.length === 2) say({ heard, mine: typeof pylonHost.post }) })";
    let mut page = engine.document(&body, script);
    // The frames' scripts may run before the page listens, so it asks again.
    let (heard, _) = page.said_with_bytes("heard");
    for frame in heard.as_array().unwrap() {
        assert_eq!(frame["own"], "undefined");
        assert_eq!(frame["reach"], "SecurityError");
        assert_eq!(frame["origin"], "null");
    }
    std::thread::sleep(Duration::from_millis(300));
    for event in page.told() {
        if let SurfaceEvent::Page(event) = event {
            panic!("a frame reached the client: {event:?}");
        }
    }
}

#[test]
fn a_page_goes_nowhere_and_opens_nothing() {
    let Some(engine) = engine() else { return };
    let script = "say({ ready: 1 });
        pylonHost.onMessage = (code) => { (0, eval)(code); say({ done: code }) }
        const click = (attributes) => { const a = document.createElement('a');
          Object.assign(a, attributes); document.body.append(a); a.click() }
        const submit = (action) => { const f = document.createElement('form');
          f.action = action; document.body.append(f); f.submit() }";
    let mut page = engine.document("", script);
    page.said("ready");
    for (code, url) in [
        (
            "location.href = 'https://example.invalid/a'",
            "https://example.invalid/a",
        ),
        (
            "location.replace('http://example.invalid/b')",
            "http://example.invalid/b",
        ),
        (
            "click({ href: 'https://example.invalid/e' })",
            "https://example.invalid/e",
        ),
        (
            "submit('https://example.invalid/f')",
            "https://example.invalid/f?",
        ),
    ] {
        page.surface.post_document(code, None);
        page.said("done");
        let (opened, by_user) = page.wait(code, SOON, |event| match event {
            SurfaceEvent::OpenExternal { url, by_user } => Some((url.clone(), *by_user)),
            _ => None,
        });
        assert_eq!((opened.as_str(), by_user), (url, false), "{code}");
    }
    // What a person's click in the page opens is told as theirs. The engine takes no click on a page
    // that has not been drawn yet.
    page.first_picture();
    for (code, url) in [
        (
            "window.open('https://example.invalid/c')",
            "https://example.invalid/c",
        ),
        (
            "click({ href: 'https://example.invalid/d', target: '_blank' })",
            "https://example.invalid/d",
        ),
        (
            "location.href = 'https://example.invalid/g'",
            "https://example.invalid/g",
        ),
    ] {
        let on_click = format!("onpointerup = () => {{ onpointerup = null; {code} }}");
        page.surface.post_document(&on_click, None);
        page.said("done");
        click(&page.surface, 50.0, 50.0);
        let (opened, by_user) = page.wait(code, SOON, |event| match event {
            SurfaceEvent::OpenExternal { url, by_user } => Some((url.clone(), *by_user)),
            _ => None,
        });
        assert_eq!((opened.as_str(), by_user), (url, true), "{code}");
    }
    // Nothing of these is passed on, and none of them takes the page away. That without a click no
    // page opens another is the engine's own doing.
    for code in [
        "window.open('https://example.invalid/h')",
        "location.href = 'file:///etc/passwd'",
        "window.open('file:///etc/passwd')",
        "window.open('javascript:1')",
        "window.open('about:blank')",
        "location.href = 'mailto:a@example.invalid'",
        "location.href = 'data:text/html,x'",
        "location.href = 'chrome://version'",
        "location.href = 'https://shell.invalid/999'",
        "alert(1)",
        "confirm(2)",
        "prompt(3)",
        "print()",
        "click({ href: 'data:text/plain,x', download: 'x.txt' })",
        "document.body.requestFullscreen().catch(() => 0)",
        "navigator.mediaDevices?.getUserMedia({ audio: true }).then(() => say({ error: 'heard' }), () => 0)",
        "Notification.requestPermission()",
    ] {
        page.surface.post_document(code, None);
        assert_eq!(page.said("done"), json!(code));
    }
    std::thread::sleep(Duration::from_millis(500));
    for event in page.told() {
        assert!(
            !matches!(
                event,
                SurfaceEvent::OpenExternal { .. } | SurfaceEvent::Page(_)
            ),
            "{event:?}"
        );
    }
    page.surface
        .post_document("say({ still: location.href })", None);
    let still = page.said("still");
    assert!(
        still
            .as_str()
            .unwrap()
            .starts_with("https://shell.invalid/")
    );
}

#[test]
fn the_processes_that_run_pages_are_confined() {
    let Some(engine) = engine() else { return };
    let mut page = engine.document("", "say({ ready: 1 })");
    page.said("ready");
    page.first_picture();
    let report = engine.host.sandbox().expect("the helper has looked");
    eprintln!("{report:#?}");
    assert!(report.renderers_confined);
    assert!(report.processes.iter().any(|(kind, _)| kind == "page"));
}

/// The same look from outside the helper, which could be wrong about itself.
#[test]
fn the_system_says_the_same_of_them() {
    let Some(engine) = engine() else { return };
    let mut page = engine.document("", "say({ ready: 1 })");
    page.said("ready");
    let all = system::family(engine.host.helper_pid().unwrap());
    let pages: Vec<bool> = all.into_iter().filter_map(system::page).collect();
    assert!(
        !pages.is_empty() && pages.iter().all(|confined| *confined),
        "{pages:?}"
    );
}

#[test]
fn messages_of_every_size_cross_in_order() {
    let Some(engine) = engine() else { return };
    let script =
        "pylonHost.onMessage = (json, buffer) => pylonHost.post(json, buffer); say({ ready: 1 })";
    let mut page = engine.document("", script);
    page.said("ready");
    let sizes = [
        0usize,
        1,
        1024,
        65_000,
        66_000,
        3,
        5_000_000,
        8 * 1024 * 1024 + 300,
        7,
    ];
    for (at, size) in sizes.iter().enumerate() {
        let bytes: Vec<u8> = (0..*size).map(|i| (i * 31 + at) as u8).collect();
        page.surface
            .post_document(&json!({ "at": at }).to_string(), Some(&bytes));
    }
    page.surface.post_document(
        &json!({ "at": "none", "text": "\u{e9}\u{1f600}\u{0}x" }).to_string(),
        None,
    );
    for (at, size) in sizes.iter().enumerate() {
        let (heard, bytes) = page.said_with_bytes("at");
        assert_eq!(heard, json!(at));
        let bytes = bytes.expect("bytes, if none in number");
        assert_eq!(bytes.len(), *size);
        assert!(
            bytes
                .iter()
                .enumerate()
                .all(|(i, b)| *b == (i * 31 + at) as u8)
        );
    }
    let (heard, bytes) = page.said_with_bytes("text");
    assert_eq!((heard, bytes), (json!("\u{e9}\u{1f600}\u{0}x"), None));
}

#[test]
fn a_hidden_page_gives_no_pictures_and_goes_on() {
    let Some(engine) = engine() else { return };
    let script = "let n = 0; const tick = () => { n++; document.body.style.background =
        n % 2 ? '#f00' : '#0f0'; requestAnimationFrame(tick) }; tick();
        let beats = 0; setInterval(() => beats++, 50);
        pylonHost.onMessage = () => { say({ beats, frames: n }); beats = n = 0 }";
    let mut page = engine.document("", script);
    page.first_picture();
    std::thread::sleep(Duration::from_secs(1));
    let measured = |page: &mut common::Opened| {
        page.surface.post_document("", None);
        page.said("beats");
        let before = page.surface.figures().painted;
        std::thread::sleep(Duration::from_secs(2));
        page.surface.post_document("", None);
        let (beats, _) = page.said_with_bytes("beats");
        (
            beats.as_u64().unwrap(),
            page.surface.figures().painted - before,
        )
    };
    let (beats, painted) = measured(&mut page);
    assert!(
        beats >= 35 && painted > 90,
        "shown: {beats} beats, {painted} pictures"
    );
    page.surface.set_hidden(true);
    std::thread::sleep(Duration::from_millis(300));
    let (beats, painted) = measured(&mut page);
    assert!(
        beats >= 35 && painted == 0,
        "hidden: {beats} beats, {painted} pictures"
    );
    page.surface.take_frame();
    page.surface.set_hidden(false);
    page.first_picture();
    // The engine finishes the long frame it is in before it goes back to its full rate.
    std::thread::sleep(Duration::from_secs(1));
    let (beats, painted) = measured(&mut page);
    assert!(
        beats >= 35 && painted > 90,
        "shown again: {beats} beats, {painted} pictures"
    );
    assert_eq!(page.surface.figures().wrong, 0);
}

#[test]
fn a_page_whose_process_dies_is_told_and_another_can_be_opened() {
    let Some(engine) = engine() else { return };
    let mut page = engine.document("", "say({ ready: 1 })");
    page.said("ready");
    end_pages(&engine);
    let why = page.wait("end", SOON, |event| match event {
        SurfaceEvent::Stopped(why) => Some(why.clone()),
        _ => None,
    });
    assert!(matches!(why, Stopped::PageCrashed(_)), "{why:?}");
    assert_eq!(engine.host.state(), HelperState::Running);
    let mut again = engine.document("", "say({ ready: 1 })");
    again.said("ready");
    again.first_picture();
}

fn end_pages(engine: &common::Engine) {
    for pid in system::family(engine.host.helper_pid().unwrap()) {
        if system::page(pid).is_some() {
            system::kill(pid);
        }
    }
}

#[test]
fn a_list_of_choices_that_is_open_is_in_the_picture() {
    let Some(engine) = engine() else { return };
    let body = "<style>select { position: fixed; left: 20px; top: 20px; width: 200px; height: 30px;
        appearance: base; font: 16px sans-serif } option { background: #0f0; color: #0f0 }</style>
        <select id=s><option>a<option>b<option>c<option>d</select>";
    let script = "say({ ready: 1 }); s.addEventListener('change', () => say({ chosen: s.value }))";
    let mut page = engine.document(body, script);
    page.said("ready");
    let below = |frame: &pylon_web_host::Frame| pixel(frame, 150, 80);
    let shut = page.first_picture();
    assert_eq!(below(&shut), [255; 4]);
    page.surface.set_focused(true);
    click(&page.surface, 100.0, 35.0);
    page.picture("the open list", |frame| below(frame) != [255; 4]);
    std::thread::sleep(Duration::from_millis(200));
    click(&page.surface, 100.0, 80.0);
    page.said("chosen");
    page.picture("the list gone", |frame| below(frame) == [255; 4]);
}

fn click(surface: &pylon_web_host::Surface, x: f32, y: f32) {
    use pylon_web_host::{Button, Buttons, Modifiers, Pointer, PointerAction, PointerKind};
    let pointer = |action, left| Pointer {
        kind: PointerKind::Mouse,
        action,
        x,
        y,
        buttons: Buttons {
            left,
            ..Default::default()
        },
        modifiers: Modifiers::default(),
        pressure: None,
    };
    let (button, clicks) = (Button::Left, 1);
    surface.pointer(pointer(PointerAction::Move, false));
    surface.pointer(pointer(PointerAction::Down { button, clicks }, true));
    surface.pointer(pointer(PointerAction::Up { button, clicks }, false));
}

#[test]
fn two_pages_are_apart() {
    let Some(engine) = engine() else { return };
    let mut first = engine.document("<style>body { background: #f00 }</style>", "say({ me: 1 })");
    let mut spec = document_spec("", "");
    spec.page = Page::Document(document(
        "<style>body { background: #0f0 }</style>",
        "say({ me: 2 })",
    ));
    let mut second = engine.open(SurfaceSpec { width: 200, ..spec });
    assert_eq!((first.said("me"), second.said("me")), (json!(1), json!(2)));
    let frame = first.picture("red", |frame| pixel(frame, 5, 5) == RED);
    assert_eq!(frame.width, 400);
    let frame = second.picture("green", |frame| pixel(frame, 5, 5) == GREEN);
    assert_eq!(frame.width, 200);
    drop(first);
    assert!(second.surface.resize(300, 200, 1.0));
    second.picture("another size", |frame| frame.width == 300);
}
