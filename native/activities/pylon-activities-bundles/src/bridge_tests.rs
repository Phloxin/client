use std::collections::BTreeMap;

use pylon_activities_api::frames::decode_control;
use serde_json::json;

use super::*;
use crate::test_files::electron_dir;

fn read(json: Value) -> Result<UiMessage, Dropped> {
    read_ui_message(json.into(), &[])
}

fn read_with(json: Value, bytes: &[u8]) -> Result<UiMessage, Dropped> {
    let bytes = Some(bytes.to_vec());
    read_ui_message(RawUiMessage { json, bytes }, &[])
}

/// `base` with the fields of `changes` put over it.
fn with(mut base: Value, changes: Value) -> Value {
    let Value::Object(changes) = changes else {
        panic!("changes are an object");
    };
    base.as_object_mut().unwrap().extend(changes);
    base
}

/// `base` without one of its fields.
fn without(mut base: Value, name: &str) -> Value {
    base.as_object_mut().unwrap().remove(name).unwrap();
    base
}

#[test]
fn ready_status_and_input_are_read_as_they_are() {
    assert_eq!(read(json!({"type": "ready"})), Ok(UiMessage::Ready));
    for busy in [true, false] {
        assert_eq!(
            read(json!({"type": "status", "busy": busy})),
            Ok(UiMessage::Status { busy })
        );
    }
    assert_eq!(
        read_with(json!({"type": "input"}), &[1, 2]),
        Ok(UiMessage::Input(vec![1, 2]))
    );
}

#[test]
fn an_action_needs_an_integer_id_from_0_to_2_pow_32_minus_1() {
    let action = |id: Value| read(json!({"type": "action", "id": id, "data": {"type": "sit"}}));
    for (id, read_as) in [(json!(0), 0), (json!(4_294_967_295_u32), u32::MAX)] {
        let data = json!({"type": "sit"});
        assert_eq!(action(id), Ok(UiMessage::Action { id: read_as, data }));
    }
    for bad in [
        json!(-1),
        json!(4_294_967_296_u64),
        json!(1.5),
        json!("1"),
        json!(null),
    ] {
        assert!(action(bad.clone()).is_err(), "{bad}");
    }
    assert!(read(json!({"type": "action", "data": 1})).is_err());
}

#[test]
fn an_action_needs_data() {
    for data in [json!(null), json!(0)] {
        assert_eq!(
            read(json!({"type": "action", "id": 1, "data": data})),
            Ok(UiMessage::Action { id: 1, data })
        );
    }
    // The bundle waits for an answer to it.
    assert!(matches!(
        read(json!({"type": "action", "id": 1})),
        Ok(UiMessage::ActionRefused { id: 1, .. })
    ));
}

#[test]
fn an_action_in_a_message_that_does_not_parse_can_still_be_answered() {
    let envelope =
        |from: &str, message: &str| format!(r#"{{"from":"{from}","message":{message}}}"#);
    let deep = "[".repeat(500) + &"]".repeat(500);
    for data in [r#""\ud83c""#, r#"{"a\udfb2":1}"#, &deep] {
        let action = envelope(
            "bundle",
            &format!(r#"{{"type":"action","id":7,"data":{data}}}"#),
        );
        assert!(serde_json::from_str::<Value>(&action).is_err(), "{data}");
        assert_eq!(unreadable_action(&action), Some(7), "{data}");
    }
    for (from, message) in [
        ("shell", r#"{"type":"action","id":7,"data":"\ud83c"}"#),
        ("bundle", r#"{"type":"export","id":7,"name":"\ud83c"}"#),
        ("bundle", r#"{"type":"action","id":-1,"data":"\ud83c"}"#),
        ("bundle", r#"{"type":"action","id":"\ud83c"}"#),
        ("bundle", r#"{"type":"action","data":"\ud83c"}"#),
        ("bundle", r#"{"type":"action","id":7,"data":"#),
    ] {
        assert_eq!(
            unreadable_action(&envelope(from, message)),
            None,
            "{message}"
        );
    }
}

#[test]
fn the_page_refuses_an_export_from_the_size_this_side_does() {
    let page = include_str!("../shell/router.js");
    assert_eq!(MAX_EXPORT_BYTES, 8 * 1024 * 1024);
    assert!(page.contains("const MAX_EXPORT_BYTES = 8 * 1024 * 1024\n"));
}

#[test]
fn anything_else_is_dropped_with_a_reason() {
    for bad in [
        json!(null),
        json!("ready"),
        json!(42),
        json!(["ready"]),
        json!({}),
        json!({"type": 7}),
        json!({"type": "init"}),
        json!({"type": "state"}),
        json!({"type": "status"}),
        json!({"type": "status", "busy": "yes"}),
        json!({"type": "input", "data": [1, 2]}),
        json!({"type": "input", "data": {}}),
    ] {
        let Err(Dropped(why)) = read(bad.clone()) else {
            panic!("{bad} was read");
        };
        assert!(!why.is_empty());
    }
}

#[test]
fn a_reason_shows_no_more_than_the_start_of_what_was_posted() {
    let long = "é".repeat(5000);
    let why = read(json!({"type": long})).unwrap_err().0;
    assert_eq!(why, format!("unknown type {}", "é".repeat(40)));
}

const VIDEO: &str = "M7lc1UVf-VE";

fn player(op: Value) -> Result<PlayerOp, Dropped> {
    read(with(json!({"type": "player"}), op)).map(|message| match message {
        UiMessage::Player(op) => op,
        other => panic!("{other:?} is not a player op"),
    })
}

#[test]
fn player_ops_are_read_as_the_player_protocol_gives_them() {
    let rect = PlayerRect {
        x: 0.0,
        y: 10.5,
        width: 640.0,
        height: 360.0,
    };
    let load = |video_id: &str, start_ms, play| PlayerOp::Load {
        video_id: video_id.to_owned(),
        start_ms,
        play,
    };
    let volume = |volume, muted| PlayerOp::Volume { volume, muted };
    for (op, read_as) in [
        (
            json!({"op": "place", "rect": {"x": 0, "y": 10.5, "width": 640, "height": 360, "extra": 1}}),
            PlayerOp::Place(Some(rect)),
        ),
        (json!({"op": "place", "rect": null}), PlayerOp::Place(None)),
        (
            json!({"op": "load", "videoId": VIDEO, "startMs": 0, "play": false}),
            load(VIDEO, 0, false),
        ),
        (
            json!({"op": "load", "videoId": "a_b-c_d-e_f", "startMs": 86_400_000, "play": true}),
            load("a_b-c_d-e_f", 86_400_000, true),
        ),
        (json!({"op": "play"}), PlayerOp::Play),
        (json!({"op": "pause"}), PlayerOp::Pause),
        (json!({"op": "unload"}), PlayerOp::Unload),
        (
            json!({"op": "seek", "positionMs": 1500}),
            PlayerOp::Seek { position_ms: 1500 },
        ),
        (
            json!({"op": "volume", "volume": 37.5, "muted": true}),
            volume(37.5, true),
        ),
        (
            json!({"op": "volume", "volume": 0, "muted": false}),
            volume(0.0, false),
        ),
        (
            json!({"op": "volume", "volume": 100, "muted": false}),
            volume(100.0, false),
        ),
        (
            json!({"op": "captions", "on": true}),
            PlayerOp::Captions { on: true },
        ),
        (
            json!({"op": "captions", "on": false}),
            PlayerOp::Captions { on: false },
        ),
        (
            json!({"op": "describe", "id": u32::MAX, "videoId": VIDEO}),
            PlayerOp::Describe {
                id: u32::MAX,
                video_id: VIDEO.to_owned(),
            },
        ),
    ] {
        assert_eq!(player(op.clone()), Ok(read_as), "{op}");
    }
    for rate in RATES {
        assert_eq!(
            player(json!({"op": "rate", "rate": rate})),
            Ok(PlayerOp::Rate(rate))
        );
    }
}

#[test]
fn a_malformed_player_op_is_dropped_with_a_reason() {
    let place = |changes| {
        let rect = json!({"x": 0, "y": 0, "width": 10, "height": 10});
        json!({"op": "place", "rect": with(rect, changes)})
    };
    let load = |changes| {
        let load = json!({"op": "load", "videoId": VIDEO, "startMs": 0, "play": true});
        with(load, changes)
    };
    for bad in [
        json!({}),
        json!({"op": "teleport"}),
        json!({"op": "place"}),
        json!({"op": "place", "rect": 5}),
        json!({"op": "place", "rect": {"x": 0, "y": 0, "width": 10}}),
        place(json!({"x": -1})),
        // What an infinite or missing number is by the time it is JSON.
        place(json!({"width": null})),
        place(json!({"y": "0"})),
        load(json!({"videoId": "M7lc1UVf-V"})),
        load(json!({"videoId": "M7lc1UVf-VEx"})),
        load(json!({"videoId": "M7lc1UVf+VE"})),
        load(json!({"startMs": -1})),
        load(json!({"startMs": 1.5})),
        load(json!({"startMs": 86_400_001})),
        load(json!({"play": "yes"})),
        without(load(json!({})), "play"),
        json!({"op": "seek"}),
        json!({"op": "seek", "positionMs": -5}),
        json!({"op": "seek", "positionMs": 86_400_001}),
        json!({"op": "volume", "volume": 101, "muted": false}),
        json!({"op": "volume", "volume": -1, "muted": false}),
        json!({"op": "volume", "volume": 50}),
        json!({"op": "volume", "volume": null, "muted": false}),
        json!({"op": "rate", "rate": 110}),
        json!({"op": "rate", "rate": "100"}),
        json!({"op": "rate", "rate": 1.5}),
        json!({"op": "captions"}),
        json!({"op": "captions", "on": "true"}),
        json!({"op": "captions", "on": 1}),
        json!({"op": "describe", "id": -1, "videoId": VIDEO}),
        json!({"op": "describe", "id": 1.5, "videoId": VIDEO}),
        json!({"op": "describe", "id": 1_u64 << 32, "videoId": VIDEO}),
        json!({"op": "describe", "id": 1, "videoId": "nope"}),
    ] {
        let Err(Dropped(why)) = player(bad.clone()) else {
            panic!("{bad} was read");
        };
        assert!(!why.is_empty());
    }
}

#[test]
fn fullscreen_needs_on_as_a_boolean() {
    for on in [true, false] {
        assert_eq!(
            read(json!({"type": "fullscreen", "on": on})),
            Ok(UiMessage::Fullscreen { on })
        );
    }
    for bad in [
        json!({}),
        json!({"on": 1}),
        json!({"on": "true"}),
        json!({"on": null}),
    ] {
        assert!(read(with(json!({"type": "fullscreen"}), bad)).is_err());
    }
}

#[test]
fn a_sound_is_read_for_a_bundle_with_the_capability_by_a_name_there_is_a_sound_for() {
    let sound = |name: Value, capabilities: &[Capability]| {
        read_ui_message(json!({"type": "sound", "name": name}).into(), capabilities)
    };
    for BundleSound { name, sound: s, .. } in BUNDLE_SOUNDS {
        assert_eq!(
            sound(json!(name), &[Capability::Sound]),
            Ok(UiMessage::Sound(s))
        );
    }
    for capabilities in [[].as_slice(), &[Capability::Player, Capability::Export]] {
        assert!(sound(json!("deal"), capabilities).is_err());
    }
    for name in [
        json!("connected"),
        json!("activity_card_deal"),
        json!("activity_card_place"),
        json!("toString"),
        json!(""),
        json!(7),
        json!(null),
    ] {
        assert!(sound(name.clone(), &[Capability::Sound]).is_err(), "{name}");
    }
    assert!(read_ui_message(json!({"type": "sound"}).into(), &[Capability::Sound]).is_err());
}

#[test]
fn the_soundpack_has_a_file_for_every_sound() {
    let Some(electron) = electron_dir() else {
        return;
    };
    for BundleSound { file, .. } in BUNDLE_SOUNDS {
        let path = electron.join(format!("assets/soundpacks/default/{file}.wav"));
        assert!(path.metadata().unwrap().len() > 44, "{file}");
    }
}

const PNG: [u8; 12] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];

fn png_of(length: usize) -> Vec<u8> {
    let mut data = PNG[..8].to_vec();
    data.resize(length, 0);
    data
}

fn export_message() -> Value {
    json!({"type": "export", "op": "save", "id": 7, "name": "whiteboard.png"})
}

fn read_export_of(json: Value, bytes: Option<Vec<u8>>) -> Result<UiMessage, Dropped> {
    read_ui_message(RawUiMessage { json, bytes }, &[Capability::Export])
}

#[test]
fn an_export_from_a_bundle_with_the_capability_is_read_as_it_is() {
    let read = |changes: Value| {
        let json = with(export_message(), changes);
        match read_export_of(json, Some(PNG.to_vec())) {
            Ok(UiMessage::Export { op, id, name, data }) => (op, id, name, data),
            other => panic!("{other:?} is not an export"),
        }
    };
    assert_eq!(
        read(json!({})),
        (ExportOp::Save, 7, "whiteboard.png".to_owned(), PNG.to_vec())
    );
    let (op, id, ..) = read(json!({"op": "share", "id": 0}));
    assert_eq!((op, id), (ExportOp::Share, 0));
    assert_eq!(read(json!({"id": u32::MAX})).1, u32::MAX);
    for name in [
        "whiteboard-2026-11-24-0930.png".to_owned(),
        "a.png".to_owned(),
        "My board 2.png".to_owned(),
        "x".repeat(96) + ".png",
    ] {
        assert_eq!(read(json!({"name": name})).2, name);
    }
    let most = read_export_of(export_message(), Some(png_of(MAX_EXPORT_BYTES)));
    let Ok(UiMessage::Export { data, .. }) = most else {
        panic!("the largest export was not read");
    };
    assert_eq!(data.len(), 8 * 1024 * 1024);
}

#[test]
fn an_export_without_the_capability_or_a_valid_id_is_dropped() {
    for capabilities in [[].as_slice(), &[Capability::Player]] {
        let message = RawUiMessage {
            json: export_message(),
            bytes: Some(PNG.to_vec()),
        };
        assert!(read_ui_message(message, capabilities).is_err());
    }
    for id in [
        json!(-1),
        json!(1_u64 << 32),
        json!(1.5),
        json!("7"),
        json!(null),
    ] {
        let json = with(export_message(), json!({"id": id}));
        assert!(read_export_of(json, Some(PNG.to_vec())).is_err(), "{id}");
    }
    let json = without(export_message(), "id");
    assert!(read_export_of(json, Some(PNG.to_vec())).is_err());
}

#[test]
fn an_export_with_a_valid_id_that_fails_a_check_is_refused_so_the_client_can_answer_it() {
    let refused = |json: Value, bytes: Option<Vec<u8>>| {
        let shown = json.to_string();
        match read_export_of(json, bytes) {
            Ok(UiMessage::ExportRefused { id: 7, why }) => assert!(!why.is_empty()),
            other => panic!("{shown} was read as {other:?}"),
        }
    };
    for bad in [
        json!({"op": "print"}),
        json!({"op": null}),
        json!({"name": "a/b.png"}),
        json!({"name": "a\\b.png"}),
        json!({"name": "../b.png"}),
        json!({"name": ".png"}),
        json!({"name": ".hidden.png"}),
        json!({"name": "b.PNG"}),
        json!({"name": "b.png.exe"}),
        json!({"name": "b.png\n"}),
        json!({"name": "b"}),
        json!({"name": "x".repeat(97) + ".png"}),
        json!({"name": "café.png"}),
        json!({"name": "a\u{0}.png"}),
        json!({"name": 5}),
    ] {
        refused(with(export_message(), bad), Some(PNG.to_vec()));
    }
    // What was posted as an array or an `ArrayBuffer` has no bytes beside it.
    refused(with(export_message(), json!({"data": PNG})), None);
    refused(with(export_message(), json!({"data": {}})), None);
    for bytes in [PNG[..4].to_vec(), vec![0; 12], png_of(MAX_EXPORT_BYTES + 1)] {
        refused(export_message(), Some(bytes));
    }
}

#[test]
fn an_action_frame_goes_out_under_the_wire_id_with_the_data_as_is() {
    let frame = action_frame(99, &json!({"type": "place", "cell": 4})).unwrap();
    assert_eq!(
        decode_control(&frame[4..]).map(Value::Object),
        Some(json!({"t": "action", "id": 99, "data": {"type": "place", "cell": 4}}))
    );
    let no_json = BTreeMap::from([(vec![1], 1)]);
    assert_eq!(action_frame(1, &no_json), Err(ActionFrameError::Invalid));
}

#[test]
fn an_action_over_the_server_limit_is_too_large_one_at_it_is_not() {
    let overhead = encode_action(7, "").unwrap().body;
    let at = "x".repeat(MAX_CONTROL_BODY - overhead);
    assert!(action_frame(7, &at).is_ok());
    assert_eq!(
        action_frame(7, &(at + "x")),
        Err(ActionFrameError::TooLarge)
    );
}

#[test]
fn room_clients_come_out_with_the_roster_name_and_avatar_ids_as_strings() {
    let [one, two, three, four] = [1, 2, 3, 4].map(ClientId::from);
    let entry = |id, name, avatar| RosterEntry { id, name, avatar };
    let roster = [
        entry(&one, "Alice", Some("data:image/png;base64,AA")),
        entry(&two, "Bob", None),
        entry(&four, "", Some("")),
    ];
    let ids = [one.clone(), two.clone(), three, four.clone()];
    assert_eq!(
        serde_json::to_value(bridge_clients(&ids, roster)).unwrap(),
        json!([
            {"id": "1", "name": "Alice", "avatar": "data:image/png;base64,AA"},
            {"id": "2", "name": "Bob", "avatar": null},
            {"id": "3", "name": "Unknown", "avatar": null},
            {"id": "4", "name": "Unknown", "avatar": null}
        ])
    );
    assert_eq!(bridge_clients(&[], roster), []);
}

#[test]
fn theme_values_are_read_for_the_fixed_variable_list_trimmed() {
    let ThemeVars(vars) = theme_vars(|name| format!(" {name}-value "));
    assert_eq!(vars.len(), THEME_VARS.len());
    for name in THEME_VARS {
        assert_eq!(vars[name], format!("{name}-value"));
    }
}
