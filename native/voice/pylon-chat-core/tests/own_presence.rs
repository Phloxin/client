//! Our own status, over a real event bus and a socket of the test's own.

mod common;

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    thread,
};

use common::{Chat, WAIT, id, log_in, serve};
use pylon_call_core::{BusConfig, EventBus, SessionLifecycle, auth::default_tls_config};
use pylon_chat_api::{ChatCommand, ChatEvent, PresenceKind};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

fn sha1(message: &[u8]) -> [u8; 20] {
    let mut state = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    let mut padded = message.to_vec();
    padded.push(0x80);
    padded.resize(padded.len().next_multiple_of(64), 0);
    if message.len() % 64 >= 56 {
        padded.resize(padded.len() + 64, 0);
    }
    let end = padded.len() - 8;
    padded[end..].copy_from_slice(&(message.len() as u64 * 8).to_be_bytes());
    for block in padded.chunks(64) {
        let mut words: Vec<u32> = block
            .chunks(4)
            .map(|word| u32::from_be_bytes(word.try_into().unwrap()))
            .collect();
        for n in 16..80 {
            words
                .push((words[n - 3] ^ words[n - 8] ^ words[n - 14] ^ words[n - 16]).rotate_left(1));
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (n, word) in words.iter().enumerate() {
            let (f, k) = match n {
                0..20 => ((b & c) | (!b & d), 0x5a827999),
                20..40 => (b ^ c ^ d, 0x6ed9eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let next = [a.rotate_left(5), f, e, k, *word];
            let next = next.into_iter().fold(0, u32::wrapping_add);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (held, more) in state.iter_mut().zip([a, b, c, d, e]) {
            *held = held.wrapping_add(more);
        }
    }
    let mut digest = [0; 20];
    for (bytes, word) in digest.chunks_mut(4).zip(state) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let bits = chunk
            .iter()
            .chain(&[0; 2])
            .take(3)
            .fold(0u32, |bits, byte| bits << 8 | u32::from(*byte));
        for digit in 0..4 {
            let shown = digit <= chunk.len();
            let at = bits >> (18 - 6 * digit) & 63;
            text.push(if shown {
                DIGITS[at as usize].into()
            } else {
                '='
            });
        }
    }
    text
}

fn upgrade(stream: &mut TcpStream) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let key = head
        .lines()
        .filter_map(|line| line.split_once(": "))
        .find(|(name, _)| name.eq_ignore_ascii_case("sec-websocket-key"))
        .unwrap()
        .1;
    let accept = base64(&sha1(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ));
    let answer = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(answer.as_bytes()).unwrap();
}

/// The next text frame, `None` when the socket ends.
fn receive(stream: &mut TcpStream) -> Option<Value> {
    loop {
        let mut head = [0; 2];
        stream.read_exact(&mut head).ok()?;
        let length = match head[1] & 0x7f {
            126 => {
                let mut long = [0; 2];
                stream.read_exact(&mut long).ok()?;
                usize::from(u16::from_be_bytes(long))
            }
            127 => panic!("no frame here is that long"),
            short => usize::from(short),
        };
        let (mut mask, mut data) = ([0; 4], vec![0; length]);
        stream.read_exact(&mut mask).ok()?;
        stream.read_exact(&mut data).ok()?;
        for (byte, mask) in data.iter_mut().zip(mask.iter().cycle()) {
            *byte ^= mask;
        }
        match head[0] & 0x0f {
            1 => return Some(serde_json::from_slice(&data).unwrap()),
            8 => return None,
            _ => {}
        }
    }
}

fn send(stream: &mut TcpStream, frame: Value) {
    let text = frame.to_string();
    let mut bytes = vec![0x81, 126];
    bytes.extend_from_slice(&(text.len() as u16).to_be_bytes());
    bytes.extend_from_slice(text.as_bytes());
    stream.write_all(&bytes).unwrap();
}

fn set(
    status: Option<PresenceKind>,
    message: Option<Option<&str>>,
    clear: Option<u64>,
) -> ChatCommand {
    ChatCommand::SetPresence {
        status,
        status_message: message.map(|message| message.map(str::to_owned)),
        clear_after_secs: clear,
    }
}

#[tokio::test]
async fn our_presence_goes_out_in_order_with_nonces_and_a_refusal_comes_back() {
    let (seen, frames) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_url = format!("ws://{}/ws?v=1", listener.local_addr().unwrap());
    thread::spawn(move || {
        let mut stream = listener.accept().unwrap().0;
        upgrade(&mut stream);
        while let Some(frame) = receive(&mut stream) {
            if frame["op"] == 1 {
                send(
                    &mut stream,
                    json!({ "op": 15, "data": { "session_id": "1", "resumed": false, "heartbeat_interval_ms": 30000 } }),
                );
                send(
                    &mut stream,
                    json!({ "op": 3, "seq": 1, "event": "Ready", "data": { "clients": [], "voice_states": [], "channels": [] } }),
                );
            } else if frame["op"] == 6 {
                if frame["data"]["status_message"] == "  " {
                    let refusal = json!({ "op": 6, "code": "invalid_request", "message": "Status message cannot be whitespace" });
                    send(
                        &mut stream,
                        json!({ "op": 0, "data": refusal, "nonce": frame["nonce"] }),
                    );
                }
                seen.send(frame).unwrap();
            }
        }
    });

    let base = serve(|_| {});
    let account = log_in(&base).await;
    let mut chat = Chat::start();
    let (tap, bus_events) = unbounded_channel();
    let config = BusConfig {
        ws_url,
        ..BusConfig::for_host("nowhere.test")
    };
    let mut bus = EventBus::start_tapped(default_tls_config(), account.clone(), config, Some(tap));
    chat.tell(SessionLifecycle::Online {
        epoch: 1,
        server: "nowhere.test".into(),
        me: id("7"),
        account,
        bus_sender: bus.sender(),
        bus_events,
    });
    assert!(matches!(chat.next().await, ChatEvent::SessionOpened { .. }));
    assert!(matches!(chat.next().await, ChatEvent::ReadyChat { .. }));

    chat.send(set(Some(PresenceKind::DoNotDisturb), None, None));
    chat.send(set(None, Some(Some("lunch")), Some(1800)));
    chat.send(set(Some(PresenceKind::Offline), Some(None), None));
    chat.send(set(None, Some(Some("  ")), None));
    let event = chat.next().await;
    assert!(
        matches!(event, ChatEvent::PresenceFailed { message } if message == "Status message cannot be whitespace")
    );
    let sent: Vec<Value> = (0..4).map(|_| frames.recv_timeout(WAIT).unwrap()).collect();
    let data: Vec<_> = sent.iter().map(|frame| frame["data"].clone()).collect();
    let expected = [
        json!({ "status": "do_not_disturb" }),
        json!({ "status_message": "lunch", "status_clear_after_secs": 1800 }),
        json!({ "status": "offline", "status_message": null }),
        json!({ "status_message": "  " }),
    ];
    assert_eq!(data, expected);
    let mut nonces: Vec<_> = sent
        .iter()
        .map(|frame| frame["nonce"].as_str().unwrap())
        .collect();
    assert!(
        nonces.iter().all(|nonce| nonce.starts_with("p-")),
        "{nonces:?}"
    );
    nonces.dedup();
    assert_eq!(nonces.len(), 4);

    bus.close(WAIT).await;
    chat.send(set(Some(PresenceKind::Away), None, None));
    assert!(matches!(
        chat.next().await,
        ChatEvent::PresenceFailed { .. }
    ));
}
