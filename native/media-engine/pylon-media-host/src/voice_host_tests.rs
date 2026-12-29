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

/// The encoder's checks as a GPU that encodes every codec answers them, at once.
fn encodes_every_codec() -> Vec<&'static str> {
    vec!["H264", "H264High", "AV1"]
}

/// The encoder's checks as a driver that hangs in them answers them: never in time.
fn encoder_checks_hang() -> Vec<&'static str> {
    std::thread::sleep(std::time::Duration::from_secs(5));
    encodes_every_codec()
}

/// The decode probe as a GPU that decodes H264 answers it, at once.
fn probe_answers_at_once() -> voice_protocol::VideoHello {
    voice_protocol::VideoHello { decode: vec![voice_protocol::CodecDecode { codec: "H264", hardware: true, software: true }], surfaces: true }
}

/// The decode probe as a driver that hangs in it answers it: never in time.
fn decode_probe_hangs() -> voice_protocol::VideoHello {
    std::thread::sleep(std::time::Duration::from_secs(5));
    probe_answers_at_once()
}

/// `hello` asked of a host whose GPU questions are `questions`, waiting at most `deadline`: the
/// `hello` said, the host's codecs after it, and how long `hello` took.
fn hello_with(questions: GpuQuestions, deadline: std::time::Duration) -> (Value, Vec<&'static str>, std::time::Duration) {
    let (mut host, lines) = host(FLAGS);
    host.gpu_questions = questions;
    host.hello_deadline = deadline;
    let began = std::time::Instant::now();
    assert!(matches!(host.line(r#"{"hello": {"protocol": 1}}"#), Next::Continue));
    let waited = began.elapsed();
    let hello = lines.borrow()[0]["hello"].clone();
    (hello, host.codecs.clone(), waited)
}

/// What `hello.video` says of a probe that did not answer in time: no hardware, no surfaces.
fn unanswered_video() -> Value {
    json!({"decode": [{"codec": "H264", "hardware": false, "software": true}], "surfaces": false})
}

#[test]
fn an_encoder_check_that_hangs_leaves_hello_at_its_deadline_with_no_hardware_no_surfaces_h264_only() {
    let deadline = std::time::Duration::from_millis(200);
    let (hello, codecs, waited) = hello_with(GpuQuestions::of(encoder_checks_hang, probe_answers_at_once), deadline);
    assert!(waited >= deadline && waited < std::time::Duration::from_secs(2), "{waited:?}");
    assert_eq!(hello["codecs"], json!(["H264"]));
    // The probe comes after the encoder's checks on the same thread: it is not answered either.
    if VIDEO_OUT {
        assert_eq!(hello["video"], unanswered_video());
    } else {
        assert!(hello.get("video").is_none(), "{hello}");
    }
    // A share then changes only to H264, without asking the GPU again.
    assert_eq!(codecs, ["H264"]);
}

#[test]
fn a_decode_probe_that_hangs_leaves_hello_at_its_deadline_with_the_codecs_the_encoders_checks_found() {
    let deadline = std::time::Duration::from_millis(200);
    let (hello, codecs, waited) = hello_with(GpuQuestions::of(encodes_every_codec, decode_probe_hangs), deadline);
    assert_eq!(hello["codecs"], json!(["H264", "H264High", "AV1"]), "hello answered after {waited:?}: {hello}");
    assert_eq!(codecs, ["H264", "H264High", "AV1"]);
    if VIDEO_OUT {
        assert!(waited >= deadline && waited < std::time::Duration::from_secs(2), "{waited:?}");
        assert_eq!(hello["video"], unanswered_video());
    } else {
        // No probe is asked where no picture is handed out: nothing to wait for.
        assert!(waited < deadline, "{waited:?}");
        assert!(hello.get("video").is_none(), "{hello}");
    }
}

#[test]
fn hello_answers_without_waiting_for_its_deadline_when_both_gpu_questions_answer() {
    let deadline = std::time::Duration::from_secs(2);
    let (hello, codecs, waited) = hello_with(GpuQuestions::of(encodes_every_codec, probe_answers_at_once), deadline);
    assert!(waited < std::time::Duration::from_secs(1), "{waited:?}");
    assert_eq!(hello["codecs"], json!(["H264", "H264High", "AV1"]));
    assert_eq!(codecs, ["H264", "H264High", "AV1"]);
    if VIDEO_OUT {
        assert_eq!(hello["video"], json!({"decode": [{"codec": "H264", "hardware": true, "software": true}], "surfaces": true}));
    } else {
        assert!(hello.get("video").is_none(), "{hello}");
    }
}

#[test]
fn hello_says_video_exactly_where_pictures_are_handed_out() {
    let (mut host, lines) = host(Flags::default());
    host.line(r#"{"hello": {"protocol": 1}}"#);
    let hello = lines.borrow()[0]["hello"].clone();
    assert_eq!(hello.get("video").is_some(), VIDEO_OUT, "{hello}");
    // On Windows the pictures stay with the host until its transport is in: no video there.
    if cfg!(target_os = "windows") {
        assert!(hello.get("video").is_none(), "{hello}");
    }
    if VIDEO_OUT {
        assert_eq!(hello["video"]["surfaces"], true);
        let codecs: Vec<&str> = hello["video"]["decode"].as_array().unwrap().iter().map(|c| c["codec"].as_str().unwrap()).collect();
        assert_eq!(codecs, ["H264", "H264High", "VP9", "AV1"]);
    }
}

/// The document's `open_voice`, with `video` as given: fields that read, whatever its transports.
#[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
fn open_voice_with(video: bool) -> String {
    request(
        "open_voice",
        json!({
          "router_rtp_capabilities": {"codecs": [], "headerExtensions": []},
          "send": {"transport": {}, "e2ee": null, "opus": "speech"},
          "receive": {"transport": {}},
          "input": {"device": "default"},
          "output": {"device": "default"},
          "settings": {"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "off",
                       "gain_control": false, "gate": false, "gate_threshold": 15},
          "muted": false,
          "deafened": false,
          "video": video}),
    )
}

#[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
fn no_surfaces() -> GpuQuestions {
    fn probe() -> voice_protocol::VideoHello {
        voice_protocol::VideoHello { surfaces: false, ..decoded_in_software() }
    }
    GpuQuestions::of(|| vec![VideoCodec::H264.name()], probe)
}

#[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
fn no_video() -> GpuQuestions {
    GpuQuestions { video: None, ..GpuQuestions::without_the_gpu() }
}

#[cfg(all(feature = "voice", any(target_os = "linux", target_os = "windows")))]
#[test]
fn a_call_with_pictures_is_fatal_from_a_sidecar_that_cannot_hand_them_out_in_two_words() {
    let mut cases = vec![(no_video(), "open_voice: this sidecar receives no video")];
    if VIDEO_OUT {
        cases.push((no_surfaces(), "open_voice: no picture can be handed out on this machine"));
    }
    for (questions, message) in cases {
        let (mut host, lines) = host(FLAGS);
        host.gpu_questions = questions;
        host.line(r#"{"hello": {"protocol": 1}}"#);
        assert!(matches!(host.line(&open_voice_with(true)), Next::Exit(1)), "{message}");
        let error = lines.borrow().iter().find(|line| line.get("error").is_some()).cloned().unwrap();
        assert_eq!((error["error"]["message"].as_str(), error["error"]["fatal"].as_bool()), (Some(message), Some(true)));
        assert_eq!(lines.borrow().last().unwrap()["closed"]["reason"], "error");
    }
}

#[cfg(all(feature = "video", any(target_os = "linux", target_os = "windows")))]
#[test]
fn a_gpu_open_that_timed_out_is_remembered_for_the_rest_of_the_call_and_tried_afresh_in_a_new_call() {
    use std::{
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };
    use pylon_media::video::decode::DecodeFailure;

    // `hello`'s questions answered with software decoding and surfaces, so that `open_voice` with
    // `video: true` succeeds on both Linux and Windows without touching a real GPU.
    fn software_video_hello() -> GpuQuestions {
        GpuQuestions { codecs: || vec![VideoCodec::H264.name()], video: Some(decoded_in_software) }
    }

    // Drives one `Host` on its own request-loop thread, reading replies with a deadline.
    struct LoopHost {
        inputs: mpsc::Sender<Input>,
        replies: mpsc::Receiver<Value>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl LoopHost {
        fn start(open_device: crate::video::DeviceOpener) -> LoopHost {
            let (inputs, receiver) = mpsc::channel();
            let (out_tx, replies) = mpsc::channel();
            let loop_inputs = inputs.clone();
            let thread = std::thread::Builder::new()
                .name("test request loop".into())
                .stack_size(LOOP_STACK)
                .spawn(move || {
                    let mut host = Host::new(
                        FLAGS,
                        move |line| out_tx.send(serde_json::from_str(line).unwrap()).is_ok(),
                        loop_inputs,
                    );
                    host.gpu_questions = software_video_hello();
                    host.voice.open_device = Some(open_device);
                    loop {
                        let next = match receiver.recv() {
                            Ok(Input::Line(line)) => host.line(&line),
                            Ok(Input::Voice(input)) => host.voice_input(input),
                            Ok(Input::EndOfInput) | Err(_) => host.end_of_input(),
                            Ok(_) => Next::Continue,
                        };
                        if matches!(next, Next::Exit(_)) {
                            break;
                        }
                    }
                })
                .unwrap();
            LoopHost { inputs, replies, thread: Some(thread) }
        }

        fn send(&self, line: Value) {
            self.inputs.send(Input::Line(line.to_string())).unwrap();
        }

        fn next(&self, name: &str, timeout: Duration) -> Value {
            let deadline = Instant::now() + timeout;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let msg = self
                    .replies
                    .recv_timeout(left.max(Duration::from_millis(1)))
                    .unwrap_or_else(|_| panic!("no `{name}` reply within {timeout:?}"));
                if let Some(body) = msg.get(name) {
                    return body.clone();
                }
            }
        }

        fn close(mut self) {
            let _ = self.inputs.send(Input::Line(r#"{"close":{}}"#.into()));
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    let caps: Value = serde_json::from_str(include_str!("../../pylon-media/testdata/node/router_rtp_capabilities.json")).unwrap();
    let transport: Value = serde_json::from_str(include_str!("../../pylon-media/testdata/transport.json")).unwrap();
    let stream_rtp: Value = serde_json::from_str(include_str!("../../pylon-media/testdata/node/consumer_stream_h264.json")).unwrap();

    let open_voice_req = || {
        json!({ "open_voice": {
            "router_rtp_capabilities": caps,
            "send": {"transport": transport, "e2ee": null, "opus": "speech"},
            "receive": {"transport": transport},
            "input": {"device": "default"},
            "output": {"device": "default"},
            "settings": {"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "off",
                         "gain_control": false, "gate": false, "gate_threshold": 15},
            "muted": false,
            "deafened": false,
            "video": true
        }})
    };

    let add_video_req = |sink: u32, mid: &str, ssrc: u32, rtx: u32| {
        let mut rtp = stream_rtp.clone();
        rtp["mid"] = json!(mid);
        rtp["encodings"][0]["ssrc"] = json!(ssrc);
        rtp["encodings"][0]["rtx"]["ssrc"] = json!(rtx);
        json!({"add_video_sink": {"sink": sink, "client": "1", "kind": "stream", "stream_key": "1:1:screen", "rtp_parameters": rtp}})
    };

    let opens = Arc::new(AtomicUsize::new(0));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    struct ReleaseOnDrop(Arc<(Mutex<bool>, Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
            self.0.1.notify_all();
        }
    }
    let _guard = ReleaseOnDrop(release.clone());

    let hanging_opener: crate::video::DeviceOpener = {
        let opens = opens.clone();
        let release = release.clone();
        Arc::new(move || {
            opens.fetch_add(1, Ordering::AcqRel);
            let done = release.0.lock().unwrap_or_else(|e| e.into_inner());
            let _ = release.1.wait_timeout_while(done, Duration::from_secs(6), |d| !*d);
            Err(DecodeFailure::Surfaces("stand-in released".into()))
        })
    };

    let call1 = LoopHost::start(hanging_opener);
    call1.send(json!({"hello": {"protocol": 1}}));
    call1.next("hello", Duration::from_secs(10));
    call1.send(open_voice_req());
    call1.next("voice_opened", Duration::from_secs(10));

    // First sink: the GPU open hangs past the deadline and is refused.
    call1.send(add_video_req(1, "10", 294_591_491, 294_591_492));
    let first_err = call1.next("error", crate::frames::GPU_DEADLINE * 4);
    let first_msg = first_err["message"].as_str().unwrap().to_owned();
    assert_eq!(first_err["sink"], 1);
    assert_eq!(first_err["fatal"], false);
    assert!(first_msg.contains("did not open within"), "unexpected first refusal: {first_msg}");
    assert_eq!(opens.load(Ordering::Acquire), 1);

    // Second and third sinks in a row: each must be refused immediately with the same text,
    // without starting a new open thread or waiting out another GPU_DEADLINE (2 s), while the
    // request loop answers another request in between well under half of GPU_DEADLINE.
    let fast_bound = crate::frames::GPU_DEADLINE / 2;
    for (sink, mid, ssrc, rtx) in [(2, "11", 294_591_493, 294_591_494), (3, "12", 294_591_495, 294_591_496)] {
        let began = Instant::now();
        call1.send(add_video_req(sink, mid, ssrc, rtx));
        call1.send(json!({"devices": {}}));
        let err = call1.next("error", Duration::from_secs(10));
        let _devices = call1.next("devices", Duration::from_secs(10));
        let elapsed = began.elapsed();
        assert_eq!(err["message"].as_str(), Some(first_msg.as_str()));
        assert_eq!(err["sink"], sink);
        assert_eq!(err["fatal"], false);
        assert!(
            elapsed < fast_bound,
            "sink {sink} + devices took {elapsed:?} (limit {fast_bound:?}, opens={})",
            opens.load(Ordering::Acquire),
        );
        assert_eq!(opens.load(Ordering::Acquire), 1, "no new open thread should start after timeout");
    }
    call1.close();

    // A new call must try opening the GPU afresh instead of inheriting the prior call's timeout.
    let fresh_opener: crate::video::DeviceOpener = {
        let opens = opens.clone();
        Arc::new(move || {
            opens.fetch_add(1, Ordering::AcqRel);
            Err(DecodeFailure::Surfaces("fresh call open failed".into()))
        })
    };
    let call2 = LoopHost::start(fresh_opener);
    call2.send(json!({"hello": {"protocol": 1}}));
    call2.next("hello", Duration::from_secs(10));
    call2.send(open_voice_req());
    call2.next("voice_opened", Duration::from_secs(10));
    call2.send(add_video_req(1, "10", 294_591_491, 294_591_492));
    let call2_err = call2.next("error", Duration::from_secs(10));
    assert_eq!(opens.load(Ordering::Acquire), 2, "new call must attempt a fresh GPU open");
    assert_eq!(call2_err["message"].as_str(), Some("add_video_sink: fresh call open failed"));
    call2.close();
}
