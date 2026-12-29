//! The room session's framing (docs/API.md "Room session"). Stream frames are a big-endian u32
//! length, then the body. Control bodies are JSON. State bodies are a kind byte, a big-endian u32
//! generation, then the activity's payload. Datagrams are a big-endian u32 seq, then the payload.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::surface::{StateFrame, StateKind};

/// The most a control frame body from the client may hold. The server closes the session over it.
pub const MAX_CONTROL_BODY: usize = 4096;

const LENGTH_PREFIX: usize = 4;

/// A control frame for `message`. None when it does not serialize to JSON.
pub fn encode_control<T: Serialize + ?Sized>(message: &T) -> Option<Vec<u8>> {
    let mut frame = vec![0; LENGTH_PREFIX];
    serde_json::to_writer(&mut frame, message).ok()?;
    let length = u32::try_from(frame.len() - LENGTH_PREFIX).ok()?;
    frame[..LENGTH_PREFIX].copy_from_slice(&length.to_be_bytes());
    Some(frame)
}

/// The JSON object in a control frame body, or None.
pub fn decode_control(body: &[u8]) -> Option<Map<String, Value>> {
    serde_json::from_slice(body).ok()
}

/// An `action` control frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedAction {
    pub frame: Vec<u8>,
    /// The body's length, without the prefix: what `MAX_CONTROL_BODY` limits.
    pub body: usize,
}

/// The `action` frame that carries `data` as it is. None when `data` does not serialize.
pub fn encode_action<T: Serialize + ?Sized>(id: u32, data: &T) -> Option<EncodedAction> {
    #[derive(Serialize)]
    struct Action<'a, T: ?Sized> {
        t: &'static str,
        id: u32,
        data: &'a T,
    }
    let frame = encode_control(&Action {
        t: "action",
        id,
        data,
    })?;
    let body = frame.len() - LENGTH_PREFIX;
    Some(EncodedAction { frame, body })
}

/// Splits a byte stream into frame bodies.
#[derive(Debug, Default)]
pub struct FrameReader {
    buffered: Vec<u8>,
}

impl FrameReader {
    /// Takes a chunk of any size and returns the bodies it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buffered.extend_from_slice(chunk);
        let mut bodies = Vec::new();
        let mut rest = self.buffered.as_slice();
        while let Some((length, after)) = rest.split_first_chunk::<LENGTH_PREFIX>() {
            let length = u32::from_be_bytes(*length) as usize;
            let Some((body, after)) = after.split_at_checked(length) else {
                break;
            };
            bodies.push(body.to_vec());
            rest = after;
        }
        let taken = self.buffered.len() - rest.len();
        self.buffered.drain(..taken);
        bodies
    }

    /// The body length the incomplete frame says it has, once that much of it is there.
    pub fn next_length(&self) -> Option<usize> {
        let (length, _) = self.buffered.split_first_chunk::<LENGTH_PREFIX>()?;
        Some(u32::from_be_bytes(*length) as usize)
    }

    /// Bytes held toward an incomplete frame.
    pub fn pending(&self) -> usize {
        self.buffered.len()
    }
}

/// A state frame's body. None when it is too short or of an unknown kind.
pub fn parse_state_frame(body: &[u8]) -> Option<StateFrame> {
    let (kind, rest) = body.split_first()?;
    let (generation, payload) = rest.split_first_chunk::<4>()?;
    let kind = match kind {
        0 => StateKind::Snapshot,
        1 => StateKind::Delta,
        _ => return None,
    };
    Some(StateFrame {
        kind,
        generation: u32::from_be_bytes(*generation),
        payload: payload.into(),
    })
}

pub fn encode_datagram(seq: u32, payload: &[u8]) -> Vec<u8> {
    [&seq.to_be_bytes(), payload].concat()
}

/// A datagram's seq and payload, or None when it is shorter than its seq.
pub fn decode_datagram(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (seq, payload) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_be_bytes(*seq), payload))
}

/// Whether an incoming datagram is newer than the last one taken (None before the first).
pub fn is_newer_seq(last: Option<u32>, seq: u32) -> bool {
    last.is_none_or(|last| seq > last)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn control(value: Value) -> Vec<u8> {
        encode_control(&value).unwrap()
    }

    /// Something JSON has no form for: an object's keys must be strings.
    fn unserializable() -> BTreeMap<Vec<u8>, u8> {
        BTreeMap::from([(vec![1], 1)])
    }

    #[test]
    fn a_control_frame_is_a_big_endian_length_then_the_json_body() {
        let frame = control(json!({"t": "join", "ticket": "abc"}));
        let body = br#"{"t":"join","ticket":"abc"}"#;
        assert_eq!(frame.len(), 4 + body.len());
        assert_eq!(frame[..4], [0, 0, 0, body.len() as u8]);
        assert_eq!(&frame[4..], body);
        let long = control(json!("x".repeat(256)));
        assert_eq!(long[..4], [0, 0, 1, 2]);
    }

    #[test]
    fn the_length_counts_utf8_bytes_not_characters() {
        let frame = control(json!({"s": "é🎲"}));
        let length = u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize;
        assert_eq!(length, r#"{"s":"é🎲"}"#.len());
        assert_eq!(length, frame.len() - 4);
    }

    #[test]
    fn a_control_frame_that_does_not_serialize_is_none() {
        assert_eq!(encode_control(&unserializable()), None);
    }

    #[test]
    fn a_control_body_decodes_to_its_object_anything_else_to_none() {
        assert_eq!(
            decode_control(br#"{"t":"ok","id":3,"generation":9}"#),
            Some(object(json!({"t": "ok", "id": 3, "generation": 9})))
        );
        assert_eq!(decode_control(b"[1,2]"), None);
        assert_eq!(decode_control(b"null"), None);
        assert_eq!(decode_control(b"{nope"), None);
        assert_eq!(decode_control(&[0xff, 0xfe]), None);
    }

    #[test]
    fn an_action_carries_its_data_as_is_and_reports_its_body_length() {
        let decoded = |id, data: Value| {
            let action = encode_action(id, &data).unwrap();
            assert_eq!(action.body, action.frame.len() - 4);
            decode_control(&action.frame[4..]).unwrap()
        };
        assert_eq!(
            decoded(7, json!({"type": "drop", "column": 3})),
            object(json!({"t": "action", "id": 7, "data": {"type": "drop", "column": 3}}))
        );
        assert_eq!(decoded(1, Value::Null)["data"], Value::Null);
        assert_eq!(decoded(1, json!(0))["data"], 0);
    }

    #[test]
    fn an_action_whose_data_does_not_serialize_is_refused() {
        assert_eq!(encode_action(1, &unserializable()), None);
    }

    #[test]
    fn an_action_body_can_be_measured_against_the_server_limit() {
        let body = |n: usize| encode_action(1, &"x".repeat(n)).unwrap().body;
        let overhead = body(0);
        assert_eq!(body(MAX_CONTROL_BODY - overhead), MAX_CONTROL_BODY);
        assert_eq!(body(MAX_CONTROL_BODY - overhead + 1), MAX_CONTROL_BODY + 1);
    }

    #[test]
    fn the_reader_returns_frames_split_across_any_chunking() {
        let messages = [
            json!({"t": "clients", "clients": ["1", "2"]}),
            json!({"t": "closed", "reason": "empty"}),
        ];
        let stream = messages.clone().map(control).concat();
        for size in 1..=stream.len() {
            let mut reader = FrameReader::default();
            let got: Vec<_> = stream
                .chunks(size)
                .flat_map(|chunk| reader.push(chunk))
                .map(|body| Value::Object(decode_control(&body).unwrap()))
                .collect();
            assert_eq!(got, messages, "chunks of {size}");
            assert_eq!(reader.pending(), 0);
        }
    }

    #[test]
    fn the_reader_returns_several_frames_from_one_chunk_and_holds_a_partial_one() {
        let mut reader = FrameReader::default();
        let [one, two, three] = [json!({"a": 1}), json!({"b": 2}), json!({"c": 3})].map(control);
        let got = reader.push(&[&one, &two, &three[..6]].concat());
        assert_eq!(got, [&one[4..], &two[4..]]);
        assert_eq!(reader.pending(), 6);
        assert_eq!(reader.push(&three[6..]), [&three[4..]]);
        assert_eq!(reader.pending(), 0);
    }

    #[test]
    fn the_reader_knows_how_long_the_next_frame_is_once_its_length_is_there() {
        let mut reader = FrameReader::default();
        assert_eq!(reader.next_length(), None);
        reader.push(&[0, 0, 0, 1, 7, 0xff, 0xff, 0xff]);
        assert_eq!(reader.next_length(), None);
        assert!(reader.push(&[0xfe]).is_empty());
        assert_eq!(reader.next_length(), Some(0xffff_fffe));
        let mut whole = FrameReader::default();
        whole.push(&[0, 0, 0, 1, 7]);
        assert_eq!(whole.next_length(), None);
    }

    #[test]
    fn the_reader_returns_an_empty_frame() {
        let mut reader = FrameReader::default();
        let got = reader.push(&[0, 0, 0, 0, 0, 0, 0, 2, 9, 9]);
        assert_eq!(got, [vec![], vec![9, 9]]);
        assert!(reader.push(&[]).is_empty());
    }

    #[test]
    fn a_state_frame_is_a_kind_byte_a_big_endian_generation_and_the_payload() {
        let snapshot = parse_state_frame(&[0, 0, 0, 1, 2, 123, 125]).unwrap();
        assert_eq!(snapshot.kind, StateKind::Snapshot);
        assert_eq!(snapshot.generation, 258);
        assert_eq!(*snapshot.payload, [123, 125]);
        let delta = parse_state_frame(&[1, 0xff, 0xff, 0xff, 0xff]).unwrap();
        assert_eq!(delta.kind, StateKind::Delta);
        assert_eq!(delta.generation, u32::MAX);
        assert!(delta.payload.is_empty());
    }

    #[test]
    fn a_state_frame_that_is_short_or_of_an_unknown_kind_is_none() {
        assert_eq!(parse_state_frame(&[0, 0, 0, 1]), None);
        assert_eq!(parse_state_frame(&[2, 0, 0, 0, 1]), None);
        assert_eq!(parse_state_frame(&[]), None);
    }

    #[test]
    fn a_state_frame_read_from_inside_a_larger_buffer_keeps_its_offsets() {
        let big = [9, 9, 9, 0, 0, 0, 0, 5, 42];
        let frame = parse_state_frame(&big[3..]).unwrap();
        assert_eq!(frame.generation, 5);
        assert_eq!(*frame.payload, [42]);
    }

    #[test]
    fn a_datagram_round_trips_its_seq_and_payload() {
        let datagram = encode_datagram(0x0102_0304, &[7, 8]);
        assert_eq!(datagram, [1, 2, 3, 4, 7, 8]);
        assert_eq!(
            decode_datagram(&datagram),
            Some((0x0102_0304, [7, 8].as_slice()))
        );
        assert_eq!(decode_datagram(&[0; 4]), Some((0, [].as_slice())));
        assert_eq!(decode_datagram(&[1, 2, 3]), None);
        assert_eq!(
            decode_datagram(&[9, 0, 0, 0, 1, 5][1..]),
            Some((1, [5].as_slice()))
        );
    }

    #[test]
    fn an_incoming_datagram_is_taken_only_when_newer_than_the_last_one() {
        assert!(is_newer_seq(None, 0));
        assert!(is_newer_seq(Some(0), 1));
        assert!(!is_newer_seq(Some(5), 5));
        assert!(!is_newer_seq(Some(5), 4));
    }
}
