//! What a person does, as a page hears it.

mod common;

use std::time::Duration;

use common::{Opened, SOON, engine, press, stroke};
use pylon_web_host::{
    Button, Buttons, ClipboardRequest, Composition, Cursor, Edit, Key, KeyName, Modifiers, Pointer,
    PointerAction, PointerKind, ScrollDelta, SurfaceEvent, Wheel,
};
use serde_json::{Value, json};

/// A page that tells every event it hears, and what its field then has.
fn listening(engine: &common::Engine) -> Opened {
    let body = "<style>body { touch-action: none }</style><input id=f style='position:fixed;left:10px;top:10px;width:200px;height:30px'>
        <a id=l title='A tip' href='#x' style='position:fixed;left:10px;top:100px;width:200px;height:50px;background:#ccc'></a>
        <div id=s style='position:fixed;left:250px;top:10px;width:100px;height:100px;overflow:scroll'>
        <div style='width:900px;height:900px'></div></div>";
    let script = "const names = ['pointerdown','pointerup','pointermove','pointercancel','pointerover','pointerleave',
        'mousedown','mouseup','click','dblclick','auxclick','contextmenu','wheel','keydown','keyup','keypress','beforeinput',
        'input','compositionstart','compositionupdate','compositionend','touchstart','touchend','focus','blur'];
        for (const name of names) addEventListener(name, (e) => {
          const told = { t: name, on: e.target?.id };
          for (const k of ['pointerType','pointerId','pressure','buttons','button','clientX','clientY','detail','key','code','location',
            'keyCode','repeat','ctrlKey','shiftKey','altKey','metaKey','deltaX','deltaY','deltaMode','data','inputType'])
            if (e[k] !== undefined && e[k] !== null) told[k] = e[k];
          say({ heard: told, value: f.value })
        }, true);
        s.addEventListener('scroll', () => say({ scrolled: [s.scrollLeft, s.scrollTop] }));
        pylonHost.onMessage = (code) => { (0, eval)(code); say({ done: 1 }) };
        say({ ready: 1 })";
    let mut page = engine.document(body, script);
    page.said("ready");
    page.first_picture();
    page.surface.set_focused(true);
    page
}

/// The next event of this name.
fn heard(page: &mut Opened, name: &str) -> Value {
    loop {
        let event = page.said("heard");
        if event["t"] == name {
            return event;
        }
    }
}

fn has(event: &Value, fields: Value) {
    for (name, value) in fields.as_object().unwrap() {
        let same = match (event[name].as_f64(), value.as_f64()) {
            (Some(a), Some(b)) => (a - b).abs() < 0.02,
            _ => event[name] == *value,
        };
        assert!(same, "{name} is not {value} in {event}");
    }
}

fn run(page: &mut Opened, code: &str) {
    page.surface.post_document(code, None);
    page.said("done");
}

/// The field comes to have this. What is typed and what the test asks go to the page on ways of their
/// own, so a question can arrive first.
fn has_value(page: &mut Opened, wanted: &str) {
    let until = std::time::Instant::now() + SOON;
    loop {
        page.surface.post_document("say({ field: f.value })", None);
        let value = page.said("field");
        page.said("done");
        if value == wanted {
            return;
        }
        assert!(std::time::Instant::now() < until, "{value} is not {wanted}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn selects(page: &Opened, wanted: &str) {
    let until = std::time::Instant::now() + SOON;
    while page.surface.selected_text().as_deref() != Some(wanted) {
        assert!(
            std::time::Instant::now() < until,
            "{:?}",
            page.surface.selected_text()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn key(name: KeyName, text: Option<&str>) -> Key {
    Key {
        name,
        down: true,
        repeat: false,
        modifiers: Modifiers::default(),
        text: text.map(str::to_owned),
    }
}

fn mouse(action: PointerAction, x: f32, y: f32, buttons: Buttons) -> Pointer {
    Pointer {
        kind: PointerKind::Mouse,
        action,
        x,
        y,
        buttons,
        modifiers: Modifiers::default(),
        pressure: None,
    }
}

#[test]
fn a_pointer_is_what_it_is() {
    let Some(engine) = engine() else { return };
    let mut page = listening(&engine);
    for (kind, name, pressure, expected) in [
        (PointerKind::Mouse, "mouse", None, 0.5),
        (PointerKind::Pen, "pen", Some(0.8), 0.8),
        (PointerKind::Touch { id: 7 }, "touch", Some(0.3), 0.3),
    ] {
        stroke(
            &page.surface,
            kind,
            pressure,
            &[(30.0, 200.0), (50.0, 210.0), (70.5, 220.0)],
        );
        let down = heard(&mut page, "pointerdown");
        has(
            &down,
            json!({ "pointerType": name, "clientX": 30, "clientY": 200, "buttons": 1, "button": 0 }),
        );
        has(&down, json!({ "pressure": expected }));
        let moved = heard(&mut page, "pointermove");
        has(
            &moved,
            json!({ "pointerType": name, "buttons": 1, "pressure": expected }),
        );
        let up = heard(&mut page, "pointerup");
        has(
            &up,
            json!({ "pointerType": name, "buttons": 0, "clientX": 70.5 }),
        );
        page.told();
    }
}

#[test]
fn buttons_double_clicks_and_modifiers_arrive() {
    let Some(engine) = engine() else { return };
    let mut page = listening(&engine);
    let held = |button| Buttons {
        left: button == Button::Left,
        middle: button == Button::Middle,
        right: button == Button::Right,
        ..Buttons::default()
    };
    for (button, number, mask, clicked) in [
        (Button::Left, 0, 1, "click"),
        (Button::Middle, 1, 4, "auxclick"),
        (Button::Right, 2, 2, "contextmenu"),
    ] {
        let clicks = 1;
        page.surface
            .pointer(mouse(PointerAction::Move, 40.0, 200.0, Buttons::default()));
        let mut down = mouse(
            PointerAction::Down { button, clicks },
            40.0,
            200.0,
            held(button),
        );
        down.modifiers.shift = true;
        page.surface.pointer(down);
        page.surface.pointer(mouse(
            PointerAction::Up { button, clicks },
            40.0,
            200.0,
            Buttons::default(),
        ));
        let heard_down = heard(&mut page, "mousedown");
        has(
            &heard_down,
            json!({ "button": number, "buttons": mask, "shiftKey": true }),
        );
        heard(&mut page, clicked);
    }
    for clicks in 1..=2 {
        let button = Button::Left;
        page.surface.pointer(mouse(
            PointerAction::Down { button, clicks },
            40.0,
            200.0,
            held(button),
        ));
        page.surface.pointer(mouse(
            PointerAction::Up { button, clicks },
            40.0,
            200.0,
            Buttons::default(),
        ));
    }
    heard(&mut page, "dblclick");
    page.surface
        .pointer(mouse(PointerAction::Leave, -1.0, -1.0, Buttons::default()));
}

#[test]
fn a_wheel_scrolls() {
    let Some(engine) = engine() else { return };
    let mut page = listening(&engine);
    let wheel = |delta| Wheel {
        x: 300.0,
        y: 50.0,
        delta,
        buttons: Buttons::default(),
        modifiers: Modifiers::default(),
    };
    page.surface
        .pointer(mouse(PointerAction::Move, 300.0, 50.0, Buttons::default()));
    page.surface
        .wheel(wheel(ScrollDelta::Lines { x: 0.0, y: -1.0 }));
    let down = heard(&mut page, "wheel");
    assert!(down["deltaY"].as_f64().unwrap() > 50.0, "{down}");
    assert!(page.said("scrolled")[1].as_f64().unwrap() > 0.0);
    page.surface
        .wheel(wheel(ScrollDelta::Pixels { x: -30.0, y: 0.0 }));
    let across = heard(&mut page, "wheel");
    has(&across, json!({ "deltaX": 30, "deltaY": 0 }));
}

#[test]
fn keys_are_heard_as_from_a_keyboard() {
    let Some(engine) = engine() else { return };
    let mut page = listening(&engine);
    run(&mut page, "f.focus()");
    let plain = Modifiers::default();
    let shift = Modifiers {
        shift: true,
        ..plain
    };
    let control = Modifiers {
        control: true,
        ..plain
    };
    for (name, text, modifiers, heard_key, code) in [
        (KeyName::Character('a'), Some("a"), plain, "a", 65),
        (KeyName::Character('a'), Some("A"), shift, "A", 65),
        (KeyName::Character('1'), Some("!"), shift, "!", 49),
        (
            KeyName::Character('\u{e9}'),
            Some("\u{e9}"),
            plain,
            "\u{e9}",
            0,
        ),
        (KeyName::Space, Some(" "), plain, " ", 32),
        (KeyName::Enter, None, plain, "Enter", 13),
        (KeyName::Escape, None, plain, "Escape", 27),
        (KeyName::ArrowLeft, None, plain, "ArrowLeft", 37),
        (KeyName::ArrowDown, None, plain, "ArrowDown", 40),
        (KeyName::Home, None, plain, "Home", 36),
        (KeyName::PageDown, None, plain, "PageDown", 34),
        (KeyName::F(5), None, plain, "F5", 116),
        (KeyName::Shift, None, shift, "Shift", 16),
        (KeyName::Character('z'), None, control, "z", 90),
        (KeyName::Tab, None, plain, "Tab", 9),
    ] {
        press(
            &page.surface,
            Key {
                modifiers,
                ..key(name, text)
            },
        );
        let down = heard(&mut page, "keydown");
        assert_eq!(down["key"], heard_key, "{down}");
        if code != 0 {
            assert_eq!(down["keyCode"], code, "{down}");
        }
        has(
            &down,
            json!({ "ctrlKey": modifiers.control, "shiftKey": modifiers.shift }),
        );
        assert_eq!(heard(&mut page, "keyup")["key"], heard_key);
    }
}

#[test]
fn text_is_typed_edited_and_goes_through_the_clipboard_of_the_client() {
    let Some(engine) = engine() else { return };
    let mut page = listening(&engine);
    run(&mut page, "f.focus()");
    page.wait("the caret in a field", SOON, |event| {
        (*event == SurfaceEvent::TextField(true)).then_some(())
    });
    for character in "Hell\u{f6} w".chars() {
        press(
            &page.surface,
            key(KeyName::Character(character), Some(&character.to_string())),
        );
    }
    // A character of two UTF-16 units, and a dead key's whole result.
    press(
        &page.surface,
        key(KeyName::Character('e'), Some("\u{1f600}")),
    );
    page.surface.commit_text("\u{65e5}\u{672c}");
    press(&page.surface, key(KeyName::Backspace, None));
    has_value(&mut page, "Hell\u{f6} w\u{1f600}\u{65e5}");
    let control = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    let with = |character| Key {
        modifiers: control,
        ..key(KeyName::Character(character), None)
    };
    press(&page.surface, with('a'));
    let all = "Hell\u{f6} w\u{1f600}\u{65e5}".to_owned();
    selects(&page, &all);
    let wanted = Some(ClipboardRequest::Write(all.clone()));
    assert_eq!(page.surface.key(with('c')), wanted);
    assert_eq!(page.surface.key(with('x')), wanted);
    has_value(&mut page, "");
    assert_eq!(page.surface.key(with('v')), Some(ClipboardRequest::Read));
    page.surface.paste("pasted");
    has_value(&mut page, "pasted");
    page.surface.edit(Edit::SelectAll);
    selects(&page, "pasted");
    page.surface.paste("again");
    has_value(&mut page, "again");
    run(&mut page, "f.blur()");
    page.wait("no field", SOON, |event| {
        (*event == SurfaceEvent::TextField(false)).then_some(())
    });
}

#[test]
fn an_input_method_composes() {
    let Some(engine) = engine() else { return };
    let mut page = listening(&engine);
    run(&mut page, "f.focus()");
    for text in ["\u{306b}", "\u{306b}\u{307b}"] {
        let end = text.encode_utf16().count() as u32;
        page.surface.compose(Composition::Set {
            text: text.to_owned(),
            selected: (end, end),
        });
        assert_eq!(heard(&mut page, "compositionupdate")["data"], text);
    }
    let boxes = page.wait("where it is", SOON, |event| match event {
        SurfaceEvent::Composing(boxes) if boxes.len() == 2 => Some(boxes.clone()),
        _ => None,
    });
    assert!(
        boxes[0].x >= 10 && boxes[1].x > boxes[0].x && boxes[0].height > 5,
        "{boxes:?}"
    );
    page.surface.commit_text("\u{65e5}\u{672c}");
    assert_eq!(
        heard(&mut page, "compositionend")["data"],
        "\u{65e5}\u{672c}"
    );
    has_value(&mut page, "\u{65e5}\u{672c}");
    page.surface.compose(Composition::Set {
        text: "x".to_owned(),
        selected: (1, 1),
    });
    heard(&mut page, "compositionupdate");
    page.surface.compose(Composition::Cancel);
    heard(&mut page, "compositionend");
    has_value(&mut page, "\u{65e5}\u{672c}");
    page.surface.compose(Composition::Set {
        text: "y".to_owned(),
        selected: (1, 1),
    });
    page.surface.compose(Composition::Finish);
    heard(&mut page, "compositionend");
    has_value(&mut page, "\u{65e5}\u{672c}y");
}

#[test]
fn the_cursor_and_the_tip_follow_the_pointer() {
    let Some(engine) = engine() else { return };
    let mut page = listening(&engine);
    let mut over = |x, y, wanted: Cursor| {
        page.surface
            .pointer(mouse(PointerAction::Move, x, y, Buttons::default()));
        page.wait(&format!("{wanted:?}"), SOON, |event| {
            (*event == SurfaceEvent::Cursor(wanted)).then_some(())
        });
    };
    over(50.0, 20.0, Cursor::Text);
    over(50.0, 120.0, Cursor::Pointer);
    page.wait("the tip", SOON, |event| {
        (*event == SurfaceEvent::Tooltip(Some("A tip".to_owned()))).then_some(())
    });
    page.surface
        .pointer(mouse(PointerAction::Move, 50.0, 250.0, Buttons::default()));
    page.wait("no tip", SOON, |event| {
        (*event == SurfaceEvent::Tooltip(None)).then_some(())
    });
}
