//! Every bundle this client ships, in the real browser engine, with the states the server has for it.

mod common;

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use common::{Opened, SOON, engine, pixel, press, stroke};
use pylon_activities_api::{ClientId, StateFrame, StateKind, ThemeVars};
use pylon_activities_bundles::{BridgeClient, PlayerChoice, PlayerOp, UiMessage, theme_vars};
use pylon_web_host::{
    Frame, Key, KeyName, Modifiers, Page, PageEvent, PageMessage, PointerKind, SurfaceEvent,
    SurfaceSpec,
};
use serde_json::{Value, json};

const BUNDLES: [&str; 10] = [
    "blackjack",
    "chess",
    "codewords",
    "connect4",
    "lucky_seven",
    "poker",
    "tic_tac_toe",
    "uno",
    "watch_together",
    "whiteboard",
];

/// What the server's own logic gives the second person in a room, before and after they sit down.
fn rooms() -> BTreeMap<String, Value> {
    serde_json::from_str(include_str!("rooms.json")).unwrap()
}

fn theme(background: &str) -> ThemeVars {
    theme_vars(|name| match name {
        "--color-background" | "--color-background-soft" => background.to_owned(),
        "--color-text" => "#eee".to_owned(),
        "--font-family-primary" => "sans-serif".to_owned(),
        name if name.starts_with("--border-radius") => "6px".to_owned(),
        _ => "#345".to_owned(),
    })
}

fn snapshot(generation: u32, state: &Value) -> StateFrame {
    StateFrame {
        kind: StateKind::Snapshot,
        generation,
        payload: Arc::from(serde_json::to_vec(state).unwrap()),
    }
}

fn id(id: &str) -> ClientId {
    serde_json::from_value(json!(id)).unwrap()
}

fn clients() -> Vec<BridgeClient> {
    let client = |of: &str, name: &str| BridgeClient {
        id: id(of),
        name: name.to_owned(),
        avatar: None,
    };
    vec![client("1", "Ada"), client("2", "Grace")]
}

fn spec(activity_id: &str) -> SurfaceSpec {
    let page = Page::Activity {
        activity_id: activity_id.to_owned(),
        theme: theme("#102030"),
        player: PlayerChoice::default(),
    };
    let mut spec = SurfaceSpec::new(page, 1000, 700, 1.0);
    spec.check_pictures = true;
    spec
}

fn said_by_bundle(page: &mut Opened, what: &str, wanted: impl Fn(&UiMessage) -> bool) -> UiMessage {
    page.wait(what, SOON, |event| match event {
        SurfaceEvent::Page(PageEvent::Bundle(message)) if wanted(message) => Some(message.clone()),
        _ => None,
    })
}

/// Everything a bundle gets as it joins a room.
fn join(page: &mut Opened, state: &Value) {
    said_by_bundle(page, "ready", |message| *message == UiMessage::Ready);
    let surface = &page.surface;
    surface.post(PageMessage::Init {
        you: &id("2"),
        creator: Some(&id("1")),
        clients: &clients(),
        clock_offset_ms: 12,
    });
    surface.post(PageMessage::Theme(&theme("#204060")));
    surface.post(PageMessage::State(&snapshot(3, state)));
    surface.post(PageMessage::Clients(&clients()));
    surface.post(PageMessage::Connection { joined: true });
}

fn colours(frame: &Frame) -> usize {
    let (pixels, _) = frame.pixels.as_chunks::<4>();
    pixels
        .iter()
        .collect::<std::collections::HashSet<_>>()
        .len()
}

fn key(name: KeyName) -> Key {
    Key {
        name,
        down: true,
        repeat: false,
        modifiers: Modifiers::default(),
        text: None,
    }
}

/// Goes from one button to the next with the keyboard, pressing each, until the bundle asks for a
/// seat.
fn sit(page: &mut Opened, activity_id: &str) -> (u32, Value) {
    page.surface.set_focused(true);
    for _ in 0..60 {
        press(&page.surface, key(KeyName::Tab));
        press(&page.surface, key(KeyName::Enter));
        std::thread::sleep(Duration::from_millis(60));
        for event in page.told() {
            let SurfaceEvent::Page(PageEvent::Bundle(UiMessage::Action { id, data })) = event
            else {
                continue;
            };
            if data["type"] == "sit" {
                return (id, data);
            }
            page.surface.post(PageMessage::Rejected {
                id,
                reason: "bad_action",
            });
        }
    }
    panic!("{activity_id}: no way to sit down by keyboard");
}

#[test]
fn every_bundle_starts_shows_its_room_and_gets_its_actions_answered() {
    let Some(engine) = engine() else { return };
    let rooms = rooms();
    for activity_id in BUNDLES {
        let room = &rooms[activity_id];
        let mut page = engine.open(spec(activity_id));
        join(&mut page, &room["first"]);
        // The page behind a bundle takes the theme's own colour, and the bundle draws its room.
        let frame = page.picture(&format!("{activity_id}'s room"), |frame| {
            colours(frame) > 40
        });
        assert_eq!((frame.width, frame.height), (1000, 700));
        if let Some(folder) = std::env::var_os("PYLON_WEB_PICTURES") {
            std::thread::sleep(Duration::from_millis(700));
            let frame = page.surface.take_frame().unwrap_or(frame);
            common::save(&frame, &std::path::Path::new(&folder).join(activity_id));
        }
        if activity_id == "whiteboard" {
            continue;
        }
        let (first, data) = sit(&mut page, activity_id);
        assert!(first > 0, "{activity_id}: {data}");
        page.surface.post(PageMessage::Rejected {
            id: first,
            reason: "no_free_seat",
        });
        // A bundle takes no other action until the last is answered, so this one shows the answer
        // came.
        let (second, _) = sit(&mut page, activity_id);
        assert!(second > first, "{activity_id}");
        let after = snapshot(9, &room["after"]);
        page.surface.post(PageMessage::Ok {
            id: second,
            generation: 9,
        });
        page.surface.post(PageMessage::State(&after));
        page.first_picture();
        for event in page.told() {
            let dropped = matches!(event, SurfaceEvent::Page(PageEvent::Dropped(_)));
            assert!(!dropped, "{activity_id}: {event:?}");
        }
        assert_eq!(page.surface.figures().wrong, 0);
    }
}

#[test]
fn a_stroke_on_the_whiteboard_becomes_a_mark() {
    let Some(engine) = engine() else { return };
    let first = &rooms()["whiteboard"]["first"];
    let mut sizes = Vec::new();
    for (kind, pressure) in [
        (PointerKind::Mouse, None),
        (PointerKind::Pen, Some(0.9)),
        (PointerKind::Touch { id: 4 }, None),
    ] {
        let mut page = engine.open(spec("whiteboard"));
        join(&mut page, first);
        let white = |frame: &Frame| pixel(frame, 400, 350) == [255; 4];
        page.picture("the white board", white);
        let points: Vec<_> = (0..40).map(|i| (300.0 + 5.0 * i as f32, 350.0)).collect();
        let watching = std::time::Instant::now();
        stroke(&page.surface, kind, pressure, &points);
        page.picture("the stroke", |frame| pixel(frame, 400, 350) != [255; 4]);
        eprintln!(
            "{kind:?}: drawn within {:?} of the pointer's start",
            watching.elapsed()
        );
        let action = said_by_bundle(
            &mut page,
            "a mark",
            |message| matches!(message, UiMessage::Action { data, .. } if data["t"] == "op"),
        );
        let UiMessage::Action { id, data } = action else {
            unreachable!()
        };
        let op = &data["op"];
        assert_eq!(op["tool"], "pen", "{data}");
        assert!(op["d"].as_array().unwrap().len() > 20, "{data}");
        sizes.push(op.clone());
        page.surface.post(PageMessage::Rejected {
            id,
            reason: "board_full",
        });
        page.picture("the board without the mark", white);
        let inputs = page.told().into_iter().filter(|event| {
            matches!(event, SurfaceEvent::Page(PageEvent::Bundle(UiMessage::Input(bytes)))
                if serde_json::from_slice::<Value>(bytes).is_ok())
        });
        if kind != (PointerKind::Touch { id: 4 }) {
            assert!(
                inputs.count() > 3,
                "the others see the stroke as it is drawn"
            );
        }
    }
    let width = |op: &Value| op["size"].to_string() + &op["d"].to_string();
    assert_ne!(
        width(&sizes[0]),
        width(&sizes[1]),
        "a pen's pressure counts"
    );
}

#[test]
fn a_link_typed_in_watch_together_is_looked_up_and_added() {
    let Some(engine) = engine() else { return };
    let mut page = engine.open(spec("watch_together"));
    join(&mut page, &rooms()["watch_together"]["first"]);
    page.picture("the room", |frame| colours(frame) > 40);
    page.surface.set_focused(true);
    // The button that opens the queue, then by keyboard to the first field that takes text.
    let button = (544.0, 460.0);
    stroke(&page.surface, PointerKind::Mouse, None, &[button]);
    let mut found = false;
    for _ in 0..80 {
        press(&page.surface, key(KeyName::Tab));
        std::thread::sleep(Duration::from_millis(40));
        found |= page.told().contains(&SurfaceEvent::TextField(true));
        if found {
            break;
        }
    }
    assert!(found, "the client is told that a field has the caret");
    for character in "https://youtu.be/dQw4w9WgXc".chars() {
        press(
            &page.surface,
            Key {
                text: Some(character.to_string()),
                ..key(KeyName::Character(character))
            },
        );
    }
    page.surface.commit_text("Q");
    press(&page.surface, key(KeyName::Enter));
    let asked = said_by_bundle(&mut page, "a question about the video", |message| {
        matches!(message, UiMessage::Player(PlayerOp::Describe { .. }))
    });
    let UiMessage::Player(PlayerOp::Describe { id, video_id }) = asked else {
        unreachable!()
    };
    assert_eq!(video_id, "dQw4w9WgXcQ");
    page.surface.post(PageMessage::Described {
        id,
        title: Some("A \u{e9} title"),
        playable: true,
    });
    let added = said_by_bundle(&mut page, "the video added", |message| {
        matches!(message, UiMessage::Action { .. })
    });
    let UiMessage::Action { data, .. } = added else {
        unreachable!()
    };
    let expected = json!({ "type": "add", "video_id": "dQw4w9WgXcQ", "title": "A \u{e9} title" });
    assert_eq!(data, expected);
}
