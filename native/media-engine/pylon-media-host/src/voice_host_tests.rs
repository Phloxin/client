// The process's kind as the voice requests meet it, in process: a share process refuses them, a
// sidecar without voice says so, and `hello` says whether there is voice. The voice process itself
// is tested end to end, through the binary, in tests/voice.rs.

use std::{cell::RefCell, rc::Rc};

use serde_json::{Value, json};

use super::*;

type Lines = Rc<RefCell<Vec<Value>>>;

fn host(flags: Flags) -> (Host<impl FnMut(&str) -> bool>, Lines) {
    let lines = Lines::default();
    let sink = lines.clone();
    let write = move |line: &str| {
        sink.borrow_mut().push(serde_json::from_str(line).unwrap());
        true
    };
    let (inputs, _) = mpsc::channel();
    (Host::new(flags, write, inputs), lines)
}

fn last_error(lines: &Lines) -> (String, bool) {
    let last = lines.borrow().last().cloned().unwrap();
    (last["error"]["message"].as_str().unwrap_or_default().to_owned(), last["error"]["fatal"].as_bool().unwrap_or_default())
}

fn request(name: &str, body: Value) -> String {
    let mut object = serde_json::Map::new();
    object.insert(name.into(), body);
    Value::Object(object).to_string()
}

const FLAGS: Flags = Flags { insecure_plain: true, test_hooks: true };

#[test]
fn a_voice_request_before_hello_waits_for_it() {
    let (mut host, lines) = host(FLAGS);
    assert!(matches!(host.line(&request("devices", json!({}))), Next::Continue));
    assert_eq!(last_error(&lines), ("hello must come first".into(), false));
    assert!(matches!(host.line(&request("open_voice", json!({}))), Next::Continue));
    assert_eq!(last_error(&lines), ("hello must come first".into(), false));
}

#[test]
fn hello_says_voice_exactly_when_the_sidecar_carries_it() {
    let (mut host, lines) = host(Flags::default());
    host.line(r#"{"hello": {"protocol": 1}}"#);
    let hello = lines.borrow()[0]["hello"].clone();
    if VOICE {
        assert_eq!(hello["voice"], json!({"opus": ["speech", "hifi"], "noise_suppression": ["off", "rnnoise", "standard"], "echo_reference": ["own", "loopback"]}));
    } else {
        assert!(hello.get("voice").is_none(), "{hello}");
    }
    // The share's fields as before.
    for field in ["protocol", "engine", "codecs", "sources", "audio_backends", "t_ms"] {
        assert!(hello.get(field).is_some(), "{field}");
    }
}

#[test]
fn every_voice_request_in_a_share_process_is_refused_and_the_share_goes_on() {
    let (mut host, lines) = host(FLAGS);
    host.line(r#"{"hello": {"protocol": 1}}"#);
    let path = std::env::temp_dir().join(format!("pylon-media-host-voice-share-{}.h264", std::process::id()));
    std::fs::write(&path, [0, 0, 1, 0x65, 1]).unwrap();
    let open = json!({ "open": {
        "router_rtp_capabilities": serde_json::from_str::<Value>(include_str!("../../pylon-media/testdata/router_rtp_capabilities.json")).unwrap(),
        "transport": serde_json::from_str::<Value>(include_str!("../../pylon-media/testdata/transport.json")).unwrap(),
        "e2ee": null,
        "source": {"file": {"path": path, "fps": 30}},
        "video": { "start_bitrate": 1_500_000, "max_bitrate": 8_000_000 },
    }});
    let next = host.line(&open.to_string());
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(next, Next::Continue));
    assert!(lines.borrow().last().unwrap().get("opened").is_some());
    for name in voice_protocol::REQUESTS {
        assert!(matches!(host.line(&request(name, json!({}))), Next::Continue), "{name}");
        assert_eq!(last_error(&lines), (format!("{name}: not in a share process"), false));
    }
    // The share still takes its own requests.
    let before = lines.borrow().len();
    assert!(matches!(host.line(r#"{"set_max_bitrate": {"bps": 4000000}}"#), Next::Continue));
    assert_eq!(lines.borrow().len(), before, "{:?}", lines.borrow().last());
    assert!(matches!(host.line(r#"{"close": {}}"#), Next::Exit(0)));
}

#[cfg(not(all(feature = "voice", any(target_os = "linux", target_os = "windows"))))]
#[test]
fn a_sidecar_without_voice_refuses_the_opens_as_fatal_and_the_rest_as_not() {
    for name in voice_protocol::REQUESTS {
        let (mut host, lines) = host(FLAGS);
        host.line(r#"{"hello": {"protocol": 1}}"#);
        let next = host.line(&request(name, json!({})));
        let opens = matches!(name, "open_voice" | "open_voice_preview");
        assert_eq!(matches!(next, Next::Exit(1)), opens, "{name}");
        let error = lines.borrow().iter().find(|line| line.get("error").is_some()).cloned().unwrap();
        assert_eq!((error["error"]["message"].as_str(), error["error"]["fatal"].as_bool()), (Some(format!("{name}: this sidecar has no voice").as_str()), Some(opens)));
    }
}
