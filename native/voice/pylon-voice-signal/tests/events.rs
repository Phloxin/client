// The event socket frames that join voice, get a ticket and ask to watch a stream, and the
// capabilities an Opus-only client sends, against the shapes the backend and the node read and
// write.

use pylon_voice_signal::{
    Snowflake, StreamKey,
    capabilities::opus_receive_capabilities,
    events::{
        self, ChannelType, ErrorData, EventFrame, Identified, Ready, StreamWatching, VoiceTicket,
        find_voice_channel, is_ticket_request_op, op, voice_socket_url,
    },
};
use serde_json::{Value, json};

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn the_join_and_ticket_requests_are_the_frames_the_electron_client_sends() {
    let channel = Snowflake::parse("100").unwrap();
    assert_eq!(
        parse(&events::join_voice(&channel, false, false, "c-1")),
        json!({
            "op": 5,
            "data": { "channel_id": "100", "self_mute": false, "self_deaf": false },
            "nonce": "c-1"
        })
    );
    assert_eq!(
        parse(&events::leave_voice("c-2")),
        json!({ "op": 5, "data": { "channel_id": null }, "nonce": "c-2" })
    );
    assert_eq!(
        parse(&events::request_voice_ticket("c-3")),
        json!({ "op": 14, "data": null, "nonce": "c-3" })
    );
    assert_eq!(
        parse(&events::identify("tok", Some("v"))),
        json!({ "op": 1, "data": { "token": "tok", "version": "v" } })
    );
    assert_eq!(
        parse(&events::heartbeat(Some(7))),
        json!({ "op": 2, "data": 7 })
    );
    assert_eq!(
        parse(&events::heartbeat(None)),
        json!({ "op": 2, "data": null })
    );
}

#[test]
fn the_watch_and_its_giving_back_are_the_frames_the_electron_client_sends() {
    let key: StreamKey = serde_json::from_value(json!("200:3:screen")).unwrap();
    // StreamRequest.watch with the nonce createStreamRequests adds.
    assert_eq!(
        parse(&events::watch_stream(&key, "c-4")),
        json!({ "op": 9, "data": { "stream_key": "200:3:screen" }, "nonce": "c-4" })
    );
    // StreamRequest.stopWatching, sent without a nonce: nothing answers it.
    assert_eq!(
        parse(&events::stop_watching_stream(&key)),
        json!({ "op": 10, "data": { "stream_key": "200:3:screen" } })
    );
}

#[test]
fn the_watch_is_answered_by_op_13_with_its_key_and_refused_by_op_0_naming_op_9() {
    let granted =
        EventFrame::parse(r#"{"op":13,"data":{"stream_key":"200:3:screen"},"nonce":"c-4"}"#)
            .unwrap();
    assert_eq!(granted.op, op::STREAM_WATCHING);
    assert_eq!(granted.nonce.as_deref(), Some("c-4"));
    let watching: StreamWatching = serde_json::from_value(granted.data).unwrap();
    assert_eq!(watching.stream_key.as_str(), "200:3:screen");

    let refused = EventFrame::parse(
        r#"{"op":0,"data":{"op":9,"code":"stream_not_found","message":"Stream not found"},"nonce":"c-4"}"#,
    )
    .unwrap();
    let error: ErrorData = serde_json::from_value(refused.data).unwrap();
    assert_eq!(
        (error.op, error.code.as_str()),
        (Some(op::WATCH_STREAM), "stream_not_found")
    );
    assert!(!is_ticket_request_op(error.op));
    assert_eq!(
        (
            op::WATCH_STREAM,
            op::STOP_WATCHING_STREAM,
            op::STREAM_WATCHING
        ),
        (9, 10, 13)
    );
}

#[test]
fn the_backends_replies_read_as_their_types() {
    let identified = EventFrame::parse(
        r#"{"op":15,"data":{"session_id":"9","resumed":false,"heartbeat_interval_ms":10000}}"#,
    )
    .unwrap();
    assert_eq!(identified.op, op::IDENTIFIED);
    let data: Identified = serde_json::from_value(identified.data).unwrap();
    assert_eq!(data.heartbeat_interval_ms, 10_000);

    // A server without a public voice endpoint leaves it out.
    let ticket: VoiceTicket = serde_json::from_value(json!({ "ticket": "t" })).unwrap();
    assert_eq!(ticket.voice_endpoint, None);
    let ticket: VoiceTicket =
        serde_json::from_value(json!({ "ticket": "t", "voice_endpoint": "wss://media.example" }))
            .unwrap();
    assert_eq!(
        ticket.voice_endpoint.as_deref(),
        Some("wss://media.example")
    );

    let refused = EventFrame::parse(
        r#"{"op":0,"data":{"op":14,"code":"not_in_voice","message":"No"},"nonce":"c-1"}"#,
    )
    .unwrap();
    let error: ErrorData = serde_json::from_value(refused.data).unwrap();
    assert!(is_ticket_request_op(error.op));
    assert_eq!(refused.nonce.as_deref(), Some("c-1"));
    // A frame the server could not read has no op.
    let unreadable: ErrorData =
        serde_json::from_value(json!({ "op": null, "code": "invalid_payload", "message": "x" }))
            .unwrap();
    assert!(!is_ticket_request_op(unreadable.op));

    let dispatch = EventFrame::parse(r#"{"op":3,"seq":4,"event":"Ready","data":{}}"#).unwrap();
    assert_eq!(
        (dispatch.seq, dispatch.event.as_deref()),
        (Some(4), Some("Ready"))
    );
}

#[test]
fn ready_names_voice_channels_by_id_or_name_and_says_who_is_in_voice() {
    let ready: Ready = serde_json::from_value(json!({
        "clients": [{ "id": "1", "name": "e2e-1", "avatar": "", "about": null }],
        "voice_states": [{
            "client_id": "1", "channel_id": "20", "self_mute": false, "self_deaf": false,
            "server_mute": false, "server_deaf": false, "connected": true
        }],
        "channels": [
            { "id": "10", "name": "AFK", "type": "dm" },
            { "id": "20", "name": "AFK", "type": "voice" },
            { "id": "30", "name": "20", "type": "voice" }
        ],
        "read_states": [],
        "presences": []
    }))
    .unwrap();
    assert_eq!(
        ready.voice_states[0].channel_id.as_ref().unwrap().as_str(),
        "20"
    );
    assert_eq!(ready.channels[0].channel_type, ChannelType::Dm);
    // A DM is never a voice channel, and an id wins over a name.
    assert_eq!(
        find_voice_channel(&ready.channels, "AFK")
            .unwrap()
            .id
            .as_str(),
        "20"
    );
    assert_eq!(
        find_voice_channel(&ready.channels, "20")
            .unwrap()
            .id
            .as_str(),
        "20"
    );
    assert_eq!(
        find_voice_channel(&ready.channels, "30").unwrap().name,
        "20"
    );
    assert!(find_voice_channel(&ready.channels, "10").is_none());
}

#[test]
fn the_voice_socket_url_is_built_only_from_an_origin() {
    assert_eq!(
        voice_socket_url("wss://media.example").as_deref(),
        Some("wss://media.example/voice?v=1")
    );
    assert_eq!(
        voice_socket_url(" wss://media.example:8443/ ").as_deref(),
        Some("wss://media.example:8443/voice?v=1")
    );
    assert_eq!(
        voice_socket_url("ws://10.0.0.2:3001").as_deref(),
        Some("ws://10.0.0.2:3001/voice?v=1")
    );
    for bad in [
        "",
        "media.example",
        "https://media.example",
        "wss://",
        "wss://media.example/voice",
        "wss://media.example?x=1",
    ] {
        assert_eq!(voice_socket_url(bad), None, "{bad}");
    }
}

/// Router capabilities as mediasoup lists them: Opus, then video with RTX, then header
/// extensions for both kinds in each direction.
fn router_capabilities() -> Value {
    json!({
        "codecs": [
            { "kind": "audio", "mimeType": "audio/opus", "preferredPayloadType": 100,
              "clockRate": 48000, "channels": 2,
              "parameters": { "stereo": 1, "useinbandfec": 1, "usedtx": 1 },
              "rtcpFeedback": [{ "type": "nack", "parameter": "" }, { "type": "transport-cc", "parameter": "" }] },
            { "kind": "video", "mimeType": "video/AV1", "preferredPayloadType": 101,
              "clockRate": 90000, "parameters": {}, "rtcpFeedback": [] },
            { "kind": "video", "mimeType": "video/rtx", "preferredPayloadType": 102,
              "clockRate": 90000, "parameters": { "apt": 101 }, "rtcpFeedback": [] }
        ],
        "headerExtensions": [
            { "kind": "audio", "uri": "urn:ietf:params:rtp-hdrext:sdes:mid", "preferredId": 1,
              "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "video", "uri": "urn:ietf:params:rtp-hdrext:sdes:mid", "preferredId": 1,
              "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "audio", "uri": "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
              "preferredId": 4, "preferredEncrypt": false, "direction": "sendonly" },
            { "kind": "audio",
              "uri": "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
              "preferredId": 5, "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "audio", "uri": "urn:ietf:params:rtp-hdrext:ssrc-audio-level", "preferredId": 10,
              "preferredEncrypt": false, "direction": "sendonly" },
            { "kind": "audio", "uri": "http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time",
              "preferredId": 13, "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "audio", "uri": "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay",
              "preferredId": 14, "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "audio", "uri": "urn:mediasoup:params:rtp-hdrext:packet-id", "preferredId": 11,
              "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "video", "uri": "urn:ietf:params:rtp-hdrext:ssrc-audio-level", "preferredId": 10,
              "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "audio", "uri": "urn:x:inactive", "preferredId": 12,
              "preferredEncrypt": false, "direction": "inactive" }
        ]
    })
}

#[test]
fn an_opus_only_client_receives_the_routers_opus_and_the_audio_extensions_its_session_reads() {
    let capabilities = opus_receive_capabilities(&router_capabilities()).unwrap();
    let router = router_capabilities();
    assert_eq!(capabilities["codecs"], json!([router["codecs"][0]]));
    // The mid, transport-wide-cc and the audio level, each with the router's id and its direction
    // seen from the client: the router's sendrecv stays sendrecv, its sendonly is what the client
    // receives. Extensions the session does not read are left out, as are video's and what only
    // the router receives, or nobody.
    assert_eq!(
        capabilities["headerExtensions"],
        json!([
            { "kind": "audio", "uri": "urn:ietf:params:rtp-hdrext:sdes:mid", "preferredId": 1,
              "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "audio",
              "uri": "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
              "preferredId": 5, "preferredEncrypt": false, "direction": "sendrecv" },
            { "kind": "audio", "uri": "urn:ietf:params:rtp-hdrext:ssrc-audio-level", "preferredId": 10,
              "preferredEncrypt": false, "direction": "recvonly" }
        ])
    );
    // An extension the session reads that only the router receives is left out too.
    let mut router = router_capabilities();
    for extension in router["headerExtensions"].as_array_mut().unwrap() {
        if extension["uri"] == "urn:ietf:params:rtp-hdrext:ssrc-audio-level" {
            extension["direction"] = json!("recvonly");
        }
    }
    let uris: Vec<Value> = opus_receive_capabilities(&router).unwrap()["headerExtensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|extension| extension["uri"].clone())
        .collect();
    assert!(
        !uris.contains(&json!("urn:ietf:params:rtp-hdrext:ssrc-audio-level")),
        "{uris:?}"
    );
}

#[test]
fn router_capabilities_without_opus_are_refused() {
    let mut router = router_capabilities();
    router["codecs"].as_array_mut().unwrap().remove(0);
    assert!(opus_receive_capabilities(&router).is_err());
    assert!(opus_receive_capabilities(&json!({})).is_err());
}

#[test]
fn of_several_opus_entries_only_the_first_48_khz_stereo_one_is_offered() {
    let mut router = router_capabilities();
    let stereo = router["codecs"][0].clone();
    let mut mono = stereo.clone();
    mono["preferredPayloadType"] = json!(99);
    mono["channels"] = json!(1);
    let mut second = stereo.clone();
    second["preferredPayloadType"] = json!(103);
    second["parameters"] = json!({ "stereo": 1, "useinbandfec": 0 });
    let codecs = router["codecs"].as_array_mut().unwrap();
    codecs.insert(0, mono);
    codecs.push(second);
    let capabilities = opus_receive_capabilities(&router).unwrap();
    assert_eq!(capabilities["codecs"], json!([stereo]));

    // A router whose only Opus is mono has nothing the receiving session takes.
    let mut router = router_capabilities();
    router["codecs"][0]["channels"] = json!(1);
    assert!(opus_receive_capabilities(&router).is_err());
}
